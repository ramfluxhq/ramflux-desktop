// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Native row composition around the generated, presentation-only message shell.

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, ThemeStyled as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, IntoElement, Role, TestSupportExt as _, Window, div, rems};
use ramflux_desktop_core::projection::messages::Mutation;
use ramflux_desktop_core::{
    BlockId, MessagePayload, MomentKind, ObjectAction, ParticipantKind, Receipt, Scope,
    TransferState, UiEventKind,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex, h_flex_in};
use ramflux_desktop_navigation::palette;
use ramflux_desktop_navigation::scale::{
    DesignText as _, REM_PX, design_px, space, style, text_caption,
};

use super::{MomentRow, RowState};
use crate::message_shell::{
    BubbleJoin, BubbleKind, chromeless_message_shell, message_shell_grouped,
};
use crate::{
    bubble::EventSink,
    i18n::{self, tr},
    ids::domain_id,
};

// Kit's dropdown trait is implemented only for its styled Button. This local
// adapter lets Base own an explicit retained trigger focus handle.
#[derive(IntoElement)]
struct MenuTrigger(gpui_kit::base::Button);
impl Styled for MenuTrigger {
    fn style(&mut self) -> &mut gpui_kit::StyleRefinement {
        self.0.style()
    }
}
impl InteractiveElement for MenuTrigger {
    fn interactivity(&mut self) -> &mut gpui_kit::Interactivity {
        self.0.interactivity()
    }
}
impl gpui_kit::component::Selectable for MenuTrigger {
    fn is_selected(&self) -> bool {
        gpui_kit::component::Selectable::is_selected(&self.0)
    }
    fn selected(self, selected: bool) -> Self {
        Self(self.0.selected(selected))
    }
}
impl DropdownMenu for MenuTrigger {}
impl RenderOnce for MenuTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.0
    }
}

/// Group only consecutive live messages with the same actual author, context
/// and local day. A service record, tombstone or warning starts a fresh group.
pub(crate) fn joins(previous: &MomentRow, current: &MomentRow) -> bool {
    matches!((&previous.moment.kind, &current.moment.kind), (MomentKind::Message(a), MomentKind::Message(b)) if !a.tombstone && !b.tombstone)
        && previous.moment.origin == current.moment.origin
        && previous.moment.context_id == current.moment.context_id
        && current.author_warning.is_none()
        && current.moment.at.0.saturating_sub(previous.moment.at.0) <= 300_000
        && current.moment.at >= previous.moment.at
        && current.day_header.is_none()
}

pub(crate) fn render(
    row: &MomentRow,
    body: AnyElement,
    sink: &EventSink,
    state: &RowState,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let MomentKind::Message(payload) = &row.moment.kind else {
        return body;
    };
    let theme = palette(cx);
    // Native inputs need an explicit measure; shape the actual stored lines
    // with the same font and size rather than stretching every short reply.
    let is_agent_sender = row
        .refs
        .people
        .get(&row.moment.origin)
        .is_some_and(|p| p.kind == ParticipantKind::Agent || p.ai_flag);
    let is_markdown = payload.spans.is_empty()
        && row
            .body
            .as_deref()
            .is_some_and(|b| super::markdown::should_render_markdown(b, is_agent_sender));
    let is_sticker = super::is_chromeless_sticker(row, payload);
    let body_width = (!is_sticker)
        .then(|| {
            row.body.as_ref().filter(|_| state.message_text.is_some() && !is_markdown).map(|body| {
                let style = window.text_style();
                // Measured in the face the body paints with (the window's text style
                // is not the shell's while rendering).
                let font = crate::assets::design_font(gpui_kit::FontWeight::NORMAL);
                // Bodies use the design's body size (15 px on a 15 px rem).
                let size = window.rem_size() * (theme.size_body / 15.0);
                let mut width = gpui_kit::px(0.0);
                let attachment = payload
                    .attachment
                    .as_ref()
                    .and_then(|id| row.refs.objects.get(id))
                    .and_then(|object| object.name.as_deref());
                let quote = row
                    .refs
                    .reply_excerpt
                    .as_deref()
                    .map(ramflux_desktop_navigation::row::list_text);
                let author = ramflux_desktop_navigation::row::list_text(&row.author);
                let attachment = attachment.map(ramflux_desktop_navigation::row::list_text);
                let expanded_transcript = (!row.refs.voice_transcript_collapsed)
                    .then(|| {
                        payload
                            .voice_transcript
                            .as_deref()
                            .and_then(ramflux_desktop_core::VoiceTranscriptView::ready_text)
                    })
                    .flatten();
                for line in body
                    .split('\n')
                    .chain(expanded_transcript.into_iter().flat_map(|t| t.split('\n')))
                    .chain(std::iter::once(author.as_ref()))
                    .chain(quote.as_deref())
                    .chain(attachment.as_deref())
                {
                    let line: gpui_kit::SharedString = line.to_owned().into();
                    let run = gpui_kit::TextRun {
                        len: line.len(),
                        font: font.clone(),
                        color: style.color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    width =
                        width.max(window.text_system().shape_line(line, size, &[run], None).width);
                    if width >= window.rem_size() * (theme.bubble_max / REM_PX) {
                        break;
                    }
                }
                // A file, image, or voice message keeps its own intrinsic minimum width.
                if !payload.media.is_empty() {
                    width = width.max(gpui_kit::px(super::message::MEDIA_WIDTH_PX));
                }
                if payload.voice_note.is_some() {
                    width = width.max(gpui_kit::px(super::voice_note::VOICE_BUBBLE_WIDTH_PX));
                }
                // The time sits at the end of the body line (design `RF / Bubble`):
                // reserve its width and the 8 px gap before it.
                let time: gpui_kit::SharedString = if row.moment.at.0 > 0 {
                    i18n::time_of_day(row.moment.at).into()
                } else {
                    gpui_kit::SharedString::default()
                };
                let run = gpui_kit::TextRun {
                    len: time.len(),
                    font: font.clone(),
                    color: style.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let meta = window
                    .text_system()
                    .shape_line(time, window.rem_size() * (theme.size_caption / 15.0), &[run], None)
                    .width;
                // Shell padding plus a small caret/glyph rounding allowance. Metadata
                // and attachment/quote content retain their own intrinsic minimum.
                // The selectable body keeps Kit's 4 px editor inset on each side.
                width += window.rem_size() * (8.0 / 15.0);
                // An own message also shows its receipt icon (12 px and a 4 px gap).
                let receipt = if row.outbound {
                    window.rem_size() * ((RECEIPT_PX + 4.0) / 15.0)
                } else {
                    gpui_kit::px(0.)
                };
                (width
                    + meta
                    + receipt
                    + window.rem_size() * (8.0 / 15.0)
                    + window.rem_size() * 2.0)
                    .max(window.rem_size() * 8.0)
            })
        })
        .flatten();
    let agent =
        row.refs.people.get(&row.moment.origin).is_some_and(|p| p.kind == ParticipantKind::Agent);
    let kind = if row.outbound {
        BubbleKind::Own
    } else if state.joined {
        BubbleKind::Joined
    } else {
        BubbleKind::Peer
    };
    let sender = if agent {
        crate::i18n::join(
            &ramflux_desktop_navigation::row::list_text(&row.author),
            &tr("message_ui.agent"),
        )
    } else {
        ramflux_desktop_navigation::row::list_text(&row.author)
    };
    // A member of an MLS group the SDK flags as an AI carries the AI marker
    // next to its name, as in the member list and the confirmations.
    let ai_member = !agent
        && row
            .moment
            .context_id
            .as_str()
            .starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
        && row.refs.people.get(&row.moment.origin).is_some_and(|p| p.ai_flag);
    let show_author = !state.joined || row.author_warning.is_some();
    let content = v_flex()
        .min_w_0()
        .gap(space(1.))
        .when(show_author && !row.outbound, |col| {
            col.child(
                h_flex()
                    .min_w_0()
                    .gap(space(2.))
                    .child(
                        div()
                            .id("message-sender")
                            .test_support()
                            .aria_label(sender.clone())
                            .design_text(style::secondary().weight(gpui_kit::FontWeight::SEMIBOLD))
                            .child(sender),
                    )
                    .children(ai_member.then(|| crate::identity::ai_mark("message-sender-ai", cx))),
            )
        })
        .when_some(row.author_warning.as_ref(), |col, (warning, mixed_only)| {
            col.child(crate::identity::author_warning(
                "author-name-warning",
                &row.moment.origin,
                warning,
                *mixed_only,
                cx,
            ))
        });
    let mls = row.moment.id.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX);
    let invite_link = (!mls && !payload.tombstone)
        .then(|| row.body.as_deref().and_then(ramflux_desktop_core::mls_group::extract_invite_link))
        .flatten();
    let has_invite = invite_link.is_some();
    let rendered_body: AnyElement = if let Some(link) = invite_link {
        let join_sink = sink.clone();
        v_flex()
            .id("dm-invite-card")
            .test_support()
            .gap(space(2.))
            .child(div().text_size(text_caption()).child(tr("group.invite.dm_card_title")))
            .child(
                gpui_kit::component::button::Button::new("dm-invite-join")
                    .primary()
                    .small()
                    .label(tr("group.invite.dm_card_join"))
                    .on_click(move |_, window, cx| {
                        join_sink.emit(
                            UiEventKind::MlsJoinPressed { link: link.clone(), attempt: 0 },
                            window,
                            cx,
                        );
                    }),
            )
            .into_any_element()
    } else {
        body
    };
    let is_sticker = is_sticker && !has_invite;
    let bubble_time: gpui_kit::SharedString = if row.moment.at.0 > 0 {
        i18n::time_of_day(row.moment.at).into()
    } else {
        gpui_kit::SharedString::default()
    };
    let content = if is_sticker {
        let meta_pill = h_flex().w_full().when(row.outbound, |line| line.justify_row_end()).child(
            h_flex()
                .flex_none()
                .items_center()
                .gap(space(1.))
                .px(design_px(6.0))
                .py(design_px(1.0))
                .rounded_full()
                .bg(theme.surface.opacity(0.85))
                .design_text(style::caption().line(18.0))
                .text_color(theme.secondary)
                .child(bubble_time)
                .children(receipt_meta(payload, row.outbound)),
        );
        content.child(rendered_body).child(meta_pill)
    } else {
        let is_voice_note = payload.voice_note.is_some();
        content.child(
            // The body and its time follow the message's own direction, not
            // the interface's.
            h_flex_in(super::body_direction(row))
                .w_full()
                .min_w_0()
                .items_end()
                .gap(space(2.))
                .child(div().flex_1().min_w_0().child(rendered_body))
                .child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .when(!is_voice_note, |el| el.relative().top(design_px(1.)))
                        .gap(space(1.))
                        // The time shares the body line's 24 px box (matching
                        // the 24 px voice-note pill row midline as well).
                        .design_text(style::caption().line(24.0))
                        .text_color(if row.outbound {
                            theme.outgoing_meta
                        } else {
                            theme.incoming_meta
                        })
                        .child(bubble_time)
                        .children(receipt_meta(payload, row.outbound)),
                ),
        )
    };
    let shell_id = gpui_kit::ElementId::Name(format!("{}:bubble", row.moment.id).into());
    let shell = if is_sticker {
        chromeless_message_shell(shell_id, content, cx)
    } else {
        message_shell_grouped(
            shell_id,
            kind,
            BubbleJoin { prev: state.joined, next: state.joined_next },
            content,
            cx,
        )
    };
    let has_non_empty_body = row.body.as_deref().is_some_and(|b| !b.is_empty());
    let copy_enabled = !payload.tombstone
        && row.body.is_some()
        && (payload.voice_note.is_none() || has_non_empty_body);
    let own = row.outbound;
    let deleted = payload.tombstone;
    // Actions name the message the daemon stored: one still sending (or
    // refused) has none yet; a file message keeps its text as it is.
    let accepted = !matches!(
        payload.receipt,
        Receipt::Sending
            | Receipt::Failed { .. }
            | Receipt::WaitingForNode { .. }
            | Receipt::Queued { .. }
            | Receipt::Delayed { .. }
            | Receipt::NotSent { .. }
    ) || !own;
    let editable =
        own && payload.media.is_empty() && payload.voice_note.is_none() && row.body.is_some();
    let posted_any = mls && crate::root::intent_map::mls_posted(&row.moment.id);
    let posted = own && posted_any;
    let mls_group_id =
        ramflux_desktop_core::mls_group::group_of(&row.moment.context_id).map(str::to_owned);
    let mls_post_id = row.refs.mls_post_id.clone();
    let mls_react = posted_any
        && !row.refs.mls_deleting
        && !row.refs.mls_read_only
        && mls_group_id.is_some()
        && mls_post_id.is_some();
    let mls_can_show_delete = own || row.refs.mls_is_admin;
    let mls_delete =
        mls_can_show_delete && posted_any && !row.refs.mls_deleting && !row.refs.mls_read_only;
    let notepad = ramflux_desktop_core::is_notepad_id(&row.moment.context_id);
    let mine_reactions: Vec<String> =
        payload.reactions.iter().filter(|r| r.mine).map(|r| r.token.clone()).collect();
    let can_react = !deleted
        && if mls {
            mls_react
        } else {
            accepted && !row.refs.react_gated && Mutation::React.check().is_ok()
        };
    let can_save_to_notepad = !notepad
        && !deleted
        && ((mls && posted_any && !row.refs.mls_deleting) || (!mls && accepted));
    let mls_react_pair = mls.then(|| mls_group_id.clone().zip(mls_post_id.clone())).flatten();
    let react_target = super::reaction_bar::ReactionTarget {
        moment_id: row.moment.id.clone(),
        sink: sink.clone(),
        mls: mls_react_pair,
        mine_reactions: mine_reactions.clone(),
        outbound: row.outbound,
    };
    let voice_menu =
        payload.voice_note.is_some().then_some(match payload.voice_transcript.as_deref() {
            None => VoiceMenuState::Untried { force: false },
            Some(
                ramflux_desktop_core::VoiceTranscriptView::NoSpeech
                | ramflux_desktop_core::VoiceTranscriptView::Failed { .. },
            ) => VoiceMenuState::Untried { force: true },
            Some(ramflux_desktop_core::VoiceTranscriptView::Loading { .. }) => {
                VoiceMenuState::Loading
            }
            Some(ramflux_desktop_core::VoiceTranscriptView::Ready { .. }) => {
                VoiceMenuState::Ready { collapsed: row.refs.voice_transcript_collapsed }
            }
        });
    let actions = MenuActions {
        moment_id: row.moment.id.clone(),
        sink: sink.clone(),
        copy_enabled,
        own,
        outbound: row.outbound,
        notepad,
        deleted,
        accepted,
        retry_text: own
            && matches!(payload.receipt, Receipt::Failed { .. })
            && payload.media.is_empty()
            && payload.voice_note.is_none(),
        editable,
        mls,
        mls_posted_any: posted_any && !row.refs.mls_deleting,
        mls_react,
        mls_can_show_delete,
        mls_delete,
        mls_edit: posted && editable && !row.refs.mls_deleting && !row.refs.mls_read_only,
        mls_group_id,
        mls_post_id,
        mine_reactions,
        voice_menu,
        reply_gated: row.refs.reply_gated,
        edit_gated: row.refs.edit_gated,
        react_gated: row.refs.react_gated,
        delete_gated: row.refs.delete_gated,
    };
    let react_button = can_react.then(|| {
        super::reaction_bar::hover_react_trigger("message-react-trigger", react_target, cx)
    });
    let save_button = can_save_to_notepad.then(|| {
        let save_sink = sink.clone();
        super::reaction_bar::hover_circle_button(
            "message-save-trigger",
            tr("notepad.save_action"),
            crate::assets::notepad_svg(15.0, cx.theme().muted_foreground),
            cx,
        )
        .on_click(move |_, window, cx| {
            save_sink.emit(UiEventKind::SaveToNotepadPressed, window, cx);
        })
    });
    let menu_focus = state.menu_focus.clone();
    let action_tint = super::reaction_bar::hover_action_tint(cx);
    let trigger = gpui_kit::base::Button::new("message-menu")
        .when_some(menu_focus.as_ref(), |button, focus| button.track_focus(focus))
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .size(design_px(super::reaction_bar::TRIGGER_CIRCLE_PX))
        .rounded_full()
        .hover(move |style| style.bg(action_tint))
        .focus_visible(|style| style.border_1().border_color(cx.theme().ring))
        .accessibility_label(tr("message_ui.actions"))
        .tooltip(|window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tr("message_ui.actions")).build(window, cx)
        })
        .child(Icon::new(IconName::Ellipsis).small().text_color(cx.theme().muted_foreground));
    let dropdown = actions.clone();
    let menu = MenuTrigger(trigger)
        .dropdown_menu(move |menu, window, cx| dropdown.build(menu, window, cx));
    let menu = menu.on_open_change(move |open, window, cx| {
        if !open && let Some(focus) = menu_focus.as_ref() {
            window.focus(focus, cx);
        }
    });
    let focused = state.focus.as_ref().is_some_and(|f| f.is_focused(window));
    let menu_shown = focused
        || state.highlighted
        || state.menu_focus.as_ref().is_some_and(|f| f.is_focused(window));
    let quick_react_open = super::reaction_bar::is_quick_open_for(&row.moment.id, cx);
    let indicator = failed_indicator(payload, row, sink, cx);
    // Design 02 + WA/TG reaction bar, as one elevated capsule (D4). It sits
    // on the inner side of the bubble (left of an own message, right of a
    // peer's), so it never collides with the scrollbar, and level with the
    // bubble's first line. When the quick-reaction capsule is open for this
    // message, hide the hover action bar so the two pills never double-stack.
    let action_slot = (!quick_react_open).then(|| {
        h_flex()
            .id("message-hover-bar")
            .test_support()
            .flex_none()
            .pt(design_px(4.0))
            .when(!menu_shown, |slot| {
                slot.opacity(0.).group_hover("moment-row", |style| style.opacity(1.))
            })
            .child(
                super::reaction_bar::hover_action_bar(cx)
                    .children(react_button)
                    .children(save_button)
                    .child(menu),
            )
    });
    let (lead_actions, trail_actions) =
        if row.outbound { (action_slot, None) } else { (None, action_slot) };
    v_flex()
        .id(domain_id("moment", &row.moment.id))
        .group("moment-row")
        .role(Role::ListItem)
        .aria_label(super::accessible_label(row))
        .aria_selected(state.highlighted)
        .test_support()
        .when_some(state.focus.as_ref(), |col, focus| col.track_focus(focus))
        // Enter on a focused message with one received video that may be
        // opened is the same as a click on its poster.
        .when_some(super::message::open_target(payload, &row.refs), |col, object| {
            let sink = sink.clone();
            col.on_key_down(move |event, window, cx| {
                if event.keystroke.key == "enter" && !event.is_held {
                    super::message::emit_open(object.clone(), &sink, window, cx);
                    cx.stop_propagation();
                }
            })
        })
        .w_full()
        .min_w_0()
        .gap(space(1.))
        .when_some(row.day_header.clone(), |col, day| col.child(super::day_header(day, cx)))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap(space(2.))
                .when(row.outbound, |line| line.justify_row_end())
                .children(lead_actions)
                .when(!row.outbound, |line| {
                    line.child(
                        div()
                            .id("message-avatar")
                            .test_support()
                            .aria_label(ramflux_desktop_navigation::row::initial(&row.author))
                            .flex_none()
                            .w(design_px(crate::message_shell::AVATAR_PX))
                            .when(!state.joined, |avatar| {
                                avatar.child(crate::message_shell::message_avatar(
                                    ramflux_desktop_navigation::row::initial(&row.author),
                                    is_agent_sender,
                                    cx,
                                ))
                            }),
                    )
                })
                .child(
                    v_flex()
                        .min_w_0()
                        .child(
                            h_flex()
                                .min_w_0()
                                .items_center()
                                .gap(space(2.))
                                .children(indicator)
                                .child(
                                    v_flex()
                                        .id("message-bubble")
                                        .test_support()
                                        .relative()
                                        .context_menu({
                                            let actions = actions.clone();
                                            move |menu, window, cx| actions.build(menu, window, cx)
                                        })
                                        .min_w_0()
                                        .max_w(design_px(theme.bubble_max))
                                        .when_some(body_width, |bubble, width| bubble.w(width))
                                        .when(state.highlighted, |col| {
                                            col.border_2()
                                                .border_color(cx.theme().ring)
                                                .rounded(design_px(theme.radius_bubble))
                                        })
                                        .when(focused, |col| col.focus_ring_style(window, cx))
                                        .child(shell)
                                        .children(super::reaction_bar::anchor_bounds_canvas(
                                            row.moment.id.clone(),
                                            cx,
                                        )),
                                ),
                        )
                        .children(receipt_line(payload, row, sink, cx))
                        .children(mls_receipt_line(payload, row, sink, cx)),
                )
                .children(trail_actions),
        )
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VoiceMenuState {
    Untried { force: bool },
    Loading,
    Ready { collapsed: bool },
}

/// What a message's menu offers (the actions button and the context menu
/// show the same): quick reaction pill + `+`, copy, voice transcription,
/// reply, Save to Notepad, edit (own messages), delete for me, and delete
/// for everyone. Each emits its event on the moment's sink.
#[derive(Clone)]
struct MenuActions {
    moment_id: ramflux_desktop_core::MomentId,
    sink: EventSink,
    copy_enabled: bool,
    own: bool,
    outbound: bool,
    notepad: bool,
    deleted: bool,
    accepted: bool,
    retry_text: bool,
    editable: bool,
    /// The message is a post of an MLS group.
    mls: bool,
    /// A posted MLS message not currently being deleted.
    mls_posted_any: bool,
    /// A post of an MLS group that can receive reactions now.
    mls_react: bool,
    /// Whether this viewer is allowed to see "Delete for everyone" in an MLS group (`own || is_admin`).
    mls_can_show_delete: bool,
    /// A post of an MLS group that can be deleted for everyone now.
    mls_delete: bool,
    /// An own post of an MLS group that can be edited now.
    mls_edit: bool,
    /// The MLS group id, when `mls` is true.
    mls_group_id: Option<String>,
    /// The MLS post id, when `mls` is true.
    mls_post_id: Option<String>,
    /// Reaction tokens the local account has already added on this message.
    mine_reactions: Vec<String>,
    /// Voice-note transcription menu state, when this bubble is a voice message.
    voice_menu: Option<VoiceMenuState>,
    reply_gated: bool,
    edit_gated: bool,
    react_gated: bool,
    delete_gated: bool,
}

impl MenuActions {
    fn reaction_target(&self) -> Option<super::reaction_bar::ReactionTarget> {
        if self.deleted {
            return None;
        }
        if self.mls {
            if !self.mls_react {
                return None;
            }
            let group_id = self.mls_group_id.clone()?;
            let post_id = self.mls_post_id.clone()?;
            Some(super::reaction_bar::ReactionTarget {
                moment_id: self.moment_id.clone(),
                sink: self.sink.clone(),
                mls: Some((group_id, post_id)),
                mine_reactions: self.mine_reactions.clone(),
                outbound: self.outbound,
            })
        } else if self.accepted && !self.react_gated && Mutation::React.check().is_ok() {
            Some(super::reaction_bar::ReactionTarget {
                moment_id: self.moment_id.clone(),
                sink: self.sink.clone(),
                mls: None,
                mine_reactions: self.mine_reactions.clone(),
                outbound: self.outbound,
            })
        } else {
            None
        }
    }

    fn build(
        &self,
        menu: PopupMenu,
        _window: &mut Window,
        menu_cx: &mut gpui_kit::Context<PopupMenu>,
    ) -> PopupMenu {
        if self.deleted {
            return menu.item(PopupMenuItem::new(tr("moment.message.deleted")).disabled(true));
        }
        let item = |menu: PopupMenu, label: &str, enabled: bool, kind: UiEventKind| {
            let sink = self.sink.clone();
            menu.item(
                PopupMenuItem::new(tr(label))
                    .disabled(!enabled)
                    .on_click(move |_, window, cx| sink.emit(kind.clone(), window, cx)),
            )
        };
        let mut menu = match self.reaction_target() {
            Some(target) => super::reaction_bar::prepend_menu_reaction_row(menu, target, menu_cx),
            None => menu,
        };
        menu = item(menu, "message_ui.copy", self.copy_enabled, UiEventKind::CopyMessagePressed);
        if let Some(voice_state) = self.voice_menu {
            let can_act = if self.mls { self.mls_posted_any } else { self.accepted };
            match voice_state {
                VoiceMenuState::Untried { force } => {
                    menu = item(
                        menu,
                        "moment.voice_note.transcribe",
                        can_act,
                        UiEventKind::TranscribeVoice { force },
                    );
                }
                VoiceMenuState::Loading => {
                    menu = item(
                        menu,
                        "moment.voice_note.transcribe",
                        false,
                        UiEventKind::TranscribeVoice { force: false },
                    );
                }
                VoiceMenuState::Ready { collapsed } => {
                    menu = item(
                        menu,
                        if collapsed {
                            "moment.voice_note.show_transcript"
                        } else {
                            "moment.voice_note.hide_transcript"
                        },
                        true,
                        UiEventKind::ToggleVoiceTranscript,
                    );
                    menu = item(
                        menu,
                        "moment.voice_note.copy_transcript",
                        true,
                        UiEventKind::CopyVoiceTranscriptPressed,
                    );
                }
            }
        }
        if self.retry_text {
            menu = item(menu, "moment.message.retry", true, UiEventKind::RetryMessagePressed);
        }
        menu = item(
            menu,
            "message_ui.reply",
            self.accepted && !self.reply_gated && Mutation::Reply.check().is_ok(),
            UiEventKind::ReplyPressed,
        );
        if self.mls {
            if !self.notepad {
                menu = item(
                    menu,
                    "notepad.save_action",
                    self.mls_posted_any,
                    UiEventKind::SaveToNotepadPressed,
                );
            }
            if self.own {
                menu = item(menu, "group.message.edit", self.mls_edit, UiEventKind::EditPressed);
            }
            if self.mls_can_show_delete {
                menu = item(
                    menu,
                    "group.delete.action",
                    self.mls_delete,
                    UiEventKind::DeleteForEveryonePressed,
                );
            }
            return menu;
        }
        if !self.notepad {
            menu =
                item(menu, "notepad.save_action", self.accepted, UiEventKind::SaveToNotepadPressed);
        }
        if self.own {
            menu = item(
                menu,
                "message_ui.edit",
                self.accepted
                    && self.editable
                    && !self.edit_gated
                    && Mutation::Edit.check().is_ok(),
                UiEventKind::EditPressed,
            );
        }
        if !self.notepad {
            menu = item(
                menu,
                "message_ui.delete_me",
                (self.accepted || self.retry_text)
                    && !self.delete_gated
                    && Mutation::DeleteLocal.check().is_ok(),
                UiEventKind::DeleteForMePressed,
            );
        }
        menu = item(
            menu,
            "message_ui.delete_everyone",
            self.accepted && !self.delete_gated && Mutation::DeleteEveryone.check().is_ok(),
            UiEventKind::DeleteForEveryonePressed,
        );
        menu
    }
}

/// The receipt icon beside the time (the boards draw it 14 px).
const RECEIPT_PX: f32 = 14.0;

/// The receipt beside the time of an own message (design `B23`): a clock
/// while sending, one check when sent, a double check when delivered or read.
/// A failure or a wait for the node is told under the bubble instead.
fn receipt_meta(payload: &MessagePayload, outbound: bool) -> Option<impl IntoElement> {
    use gpui_kit::assets::IconName as Catalog;
    let icon = match payload.receipt {
        _ if !outbound || payload.tombstone => return None,
        Receipt::Failed { .. } | Receipt::WaitingForNode { .. } | Receipt::NotSent { .. } => {
            return None;
        }
        Receipt::Sending | Receipt::Queued { .. } | Receipt::Delayed { .. } => Catalog::Clock,
        Receipt::Sent => Catalog::Check,
        Receipt::Delivered | Receipt::Read => Catalog::CheckCheck,
    };
    Some(
        div()
            .id("message-receipt")
            .aria_label(i18n::receipt(payload.receipt))
            .test_support()
            .child(Icon::new(icon).size(design_px(RECEIPT_PX))),
    )
}

/// Click handler invoked when the user taps a failed message's `!` badge.
type RetryAction = Box<dyn Fn(&mut Window, &mut App)>;

/// Crisp circular red `!` indicator placed immediately to the leading edge
/// (left in LTR) of a failed outgoing bubble, vertically centered. Clicking it
/// immediately retries the failed send when retryable.
fn failed_indicator(
    payload: &MessagePayload,
    row: &MomentRow,
    sink: &EventSink,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    if !row.outbound {
        return None;
    }
    match payload.receipt {
        Receipt::Failed { .. } => {
            if payload.media.is_empty() {
                let retry = sink.clone();
                Some(
                    failed_badge_button(
                        "message-retry",
                        tr("moment.message.retry"),
                        tr("moment.message.retry_hint"),
                        false,
                        cx,
                        Some(Box::new(move |window, cx| {
                            retry.emit(UiEventKind::RetryMessagePressed, window, cx)
                        })),
                    )
                    .into_any_element(),
                )
            } else {
                let retry_object = payload.media.iter().find_map(|item| {
                    let object = row.refs.objects.get(&item.object_id)?;
                    match &object.transfer {
                        TransferState::Failed { reason }
                            if !super::message::FINAL_REASONS.contains(&reason.as_str()) =>
                        {
                            Some(object.id.clone())
                        }
                        _ => None,
                    }
                });
                let on_click: Option<RetryAction> = retry_object.map(|object_id| {
                    let sink = sink.scoped(Scope::Block(BlockId::new("object-actions")));
                    Box::new(move |window: &mut Window, cx: &mut App| {
                        sink.emit(
                            UiEventKind::ObjectActionPressed {
                                object_id: object_id.clone(),
                                action: ObjectAction::Retry,
                            },
                            window,
                            cx,
                        );
                    }) as RetryAction
                });
                let disabled = on_click.is_none();
                Some(
                    failed_badge_button(
                        if disabled { "message-failed-indicator" } else { "message-retry" },
                        if disabled {
                            tr("moment.message.failed")
                        } else {
                            tr("moment.message.retry")
                        },
                        if disabled {
                            tr("moment.message.failed")
                        } else {
                            tr("moment.message.retry_hint")
                        },
                        disabled,
                        cx,
                        on_click,
                    )
                    .into_any_element(),
                )
            }
        }
        Receipt::NotSent { .. } => {
            let local = mls_local_id(row);
            let locked = row.refs.mls_locked;
            let context = row.moment.context_id.clone();
            let sink = sink.clone();
            let on_click: Option<RetryAction> =
                (!locked).then_some(local).flatten().map(|local_id| {
                    Box::new(move |window: &mut Window, cx: &mut App| {
                        sink.emit(
                            UiEventKind::MlsRetryPressed {
                                context: context.clone(),
                                local_id: local_id.clone(),
                            },
                            window,
                            cx,
                        );
                    }) as RetryAction
                });
            let disabled = on_click.is_none();
            Some(
                failed_badge_button(
                    "mls-retry",
                    tr("group.send.retry"),
                    tr("moment.message.retry_hint"),
                    disabled,
                    cx,
                    on_click,
                )
                .into_any_element(),
            )
        }
        _ => None,
    }
}

/// Renders a 20 px solid danger circle with a centered white `!` inside a 26 px
/// circular hover/hit target.
fn failed_badge_button(
    id: &'static str,
    label: gpui_kit::SharedString,
    tooltip_text: gpui_kit::SharedString,
    disabled: bool,
    cx: &App,
    on_click: Option<RetryAction>,
) -> impl IntoElement {
    let danger = palette(cx).danger;
    div()
        .id(id)
        .test_support()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(design_px(26.0))
        .rounded_full()
        .aria_label(label)
        .when_some(on_click.filter(|_| !disabled), |el, action| {
            el.cursor_pointer()
                .hover(move |s| s.bg(danger.opacity(0.14)))
                .on_click(move |_, window, cx| action(window, cx))
        })
        .when(disabled, |el| el.opacity(0.45))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip_text.clone()).build(window, cx)
        })
        .child(
            v_flex()
                .items_center()
                .justify_center()
                .size(design_px(20.0))
                .rounded_full()
                .bg(danger)
                .gap(design_px(1.5))
                .child(
                    div().w(design_px(2.0)).h(design_px(6.5)).rounded_full().bg(gpui_kit::white()),
                )
                .child(div().size(design_px(2.0)).rounded_full().bg(gpui_kit::white())),
        )
}

/// Extracts the local send identifier from an MLS own moment id (`mls:<g>:l:<id>` or `:p:<id>`).
fn mls_local_id(row: &MomentRow) -> Option<String> {
    row.moment
        .id
        .as_str()
        .strip_prefix(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(_, tail)| tail.strip_prefix("l:").or_else(|| tail.strip_prefix("p:")))
        .map(str::to_owned)
}

/// The subtle line under a bubble whose send failed or waits for the node:
/// right-aligned, unboxed, muted-danger clickable retry hint on failure, or
/// secondary waiting countdown while offline.
fn receipt_line(
    payload: &MessagePayload,
    row: &MomentRow,
    sink: &EventSink,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    if !row.outbound {
        return None;
    }
    let theme = palette(cx);
    if matches!(payload.receipt, Receipt::Failed { .. }) {
        // Media messages render their failure detail & retry control inside the
        // file row, paired with the red circular `!` button beside the bubble.
        if !payload.media.is_empty() {
            return None;
        }
        let retry = sink.clone();
        let danger = crate::tone::text(theme.danger, cx);
        let muted_danger = danger.opacity(0.85);
        return Some(
            h_flex()
                .w_full()
                .justify_row_end()
                .pt(space(1.))
                .px(space(1.))
                .child(
                    div()
                        .id("message-receipt")
                        .aria_label(i18n::receipt(payload.receipt))
                        .test_support()
                        .text_size(rems(theme.size_meta / 15.0))
                        .text_color(muted_danger)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(danger).underline())
                        .on_click(move |_, window, cx| {
                            retry.emit(UiEventKind::RetryMessagePressed, window, cx)
                        })
                        .child(tr("moment.message.retry_hint")),
                )
                .into_any_element(),
        );
    }
    if !matches!(payload.receipt, Receipt::WaitingForNode { .. }) {
        return None;
    }
    let waiting_text = match row.refs.send_retry_ms {
        Some(ms) => i18n::join(
            &i18n::receipt(payload.receipt),
            &i18n::tr_args(
                "moment.message.retry_in",
                &[("seconds", &ms.div_ceil(1000).to_string())],
            ),
        ),
        None => i18n::receipt(payload.receipt),
    };
    Some(
        h_flex()
            .id("message-receipt")
            .aria_label(i18n::receipt(payload.receipt))
            .test_support()
            .w_full()
            .justify_row_end()
            .pt(space(1.))
            .px(space(1.))
            .text_size(rems(theme.size_meta / 15.0))
            .text_color(theme.secondary)
            .child(waiting_text)
            .into_any_element(),
    )
}

/// The line under the bubble of an own MLS group post that is on its way, was
/// not sent, or is being deleted: right-aligned and unboxed, with one-click
/// retry on not-sent posts paired with the red circular `!` beside the bubble.
fn mls_receipt_line(
    payload: &MessagePayload,
    row: &MomentRow,
    sink: &EventSink,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    use ramflux_desktop_core::mls_group::{NotSentReason, QueueReason};
    let theme = palette(cx);
    let (text, failed, retry): (gpui_kit::SharedString, bool, bool) = if row.refs.mls_deleting {
        (tr("group.delete.deleting"), false, false)
    } else if let Some(code) = &row.refs.mls_delete_error {
        (tr(ramflux_desktop_core::mls_group::error_key(code)), true, false)
    } else {
        match payload.receipt {
            Receipt::Sending => (tr("group.send.sending"), false, false),
            Receipt::Queued { reason } => (tr(QueueReason::key(reason)), false, false),
            Receipt::Delayed { send_after } => (
                i18n::tr_args("group.send.delayed", &[("time", &i18n::time_of_day(send_after))]),
                false,
                false,
            ),
            Receipt::NotSent { reason } => {
                let text = match reason {
                    NotSentReason::RateLimited { resets_at: Some(at), .. } => {
                        i18n::tr_args(reason.key(), &[("time", &i18n::time_of_day(at))])
                    }
                    NotSentReason::TooLarge { max_bytes } => {
                        i18n::tr_args(reason.key(), &[("size", &i18n::format::size(max_bytes))])
                    }
                    NotSentReason::Paced { until } => i18n::tr_args(
                        reason.key(),
                        &[("time", &until.map(i18n::time_of_day).unwrap_or_default())],
                    ),
                    other => tr(other.key()),
                };
                (text, true, true)
            }
            _ => return None,
        }
    };
    let local = mls_local_id(row);
    let context = row.moment.context_id.clone();
    let locked = row.refs.mls_locked;
    let danger = crate::tone::text(theme.danger, cx);
    let color = if failed { danger.opacity(0.85) } else { theme.secondary };
    let sink = sink.clone();
    let can_retry = retry && !locked && local.is_some();
    let display_text =
        if can_retry { i18n::join(&text, &tr("group.send.retry")) } else { text.clone() };
    Some(
        h_flex()
            .w_full()
            .justify_row_end()
            .pt(space(1.))
            .px(space(1.))
            .child(
                div()
                    .id("mls-receipt")
                    .aria_label(text)
                    .test_support()
                    .text_size(rems(theme.size_meta / 15.0))
                    .text_color(color)
                    .when_some(local.filter(|_| retry && !locked), |el, local_id| {
                        el.cursor_pointer()
                            .hover(move |s| s.text_color(danger).underline())
                            .on_click(move |_, window, cx| {
                                sink.emit(
                                    UiEventKind::MlsRetryPressed {
                                        context: context.clone(),
                                        local_id: local_id.clone(),
                                    },
                                    window,
                                    cx,
                                )
                            })
                    })
                    .child(display_text),
            )
            .into_any_element(),
    )
}
