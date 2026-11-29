// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Rows of the contacts dock: a contact request (from a moment or from an
//! incoming link), a contact with its identity state and actions, and a
//! blocked participant.
//!
//! Every action emits a UI event; the root turns it into an intent. Block
//! and Remove revoke what was shared with the contact and need the confirmation.
//! Message (on an accepted contact) is navigation: it shows the direct
//! conversation with the contact, or a draft of a new one; it is disabled,
//! with the reason, while the contact is not reachable yet.
//!
//! A contact row says how far the contact is trusted, as a status the
//! SDK reports: "Verified", nothing for an identity first seen on this
//! device, and a warning with Review while an identity change waits for
//! the user (the identity change sheet accepts it). It also says whether this
//! account can reach the contact, and what kind of party it is, with how
//! far that is proven (a
//! root-signed profile, or only the contact's own claim; see
//! [`crate::identity`]). A name that looks like another principal's, or
//! mixes scripts, carries a warning with the principal id beside it. The
//! row also says where the identity it holds came from: looked up by id
//! (provisional: anyone could have registered the name first), pinned by
//! the contact's card, or confirmed.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, SharedString, Window, div};
use ramflux_desktop_core::{
    ContactAction, ContactLink, IdentityState, Moment, MomentKind, Participant, ParticipantId,
    RootSource, Scope, Store, UiEventKind, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::identity;
use crate::ids::domain_id;

/// An open contact request.
pub enum Request {
    /// A `ContactRequest` moment, answered in its context.
    Moment(Box<Moment>, Participant),
    /// An incoming contact link, answered on the participant.
    Link(Participant),
}

/// Open contact requests: moments first, then incoming links that no
/// moment presents.
pub fn requests(store: &Store) -> Vec<Request> {
    let mut list: Vec<Request> = selectors::contact_requests(store)
        .into_iter()
        .filter_map(|m| match &m.kind {
            MomentKind::ContactRequest(p) => store
                .participant(&p.from)
                .map(|from| Request::Moment(Box::new(m.clone()), from.clone())),
            _ => None,
        })
        .collect();
    let presented: Vec<ParticipantId> = list
        .iter()
        .filter_map(|r| match r {
            Request::Moment(_, from) => Some(from.id.clone()),
            Request::Link(_) => None,
        })
        .collect();
    list.extend(
        selectors::incoming_contact_requests(store)
            .into_iter()
            .filter(|p| !presented.contains(&p.id))
            // A request the daemon lists is shown as such (see `requests`).
            .filter(|p| {
                !store
                    .contact_request(&p.id, ramflux_desktop_core::RequestDirection::Incoming)
                    .is_some_and(ramflux_desktop_core::ContactRequest::awaits_answer)
            })
            .map(|p| Request::Link(p.clone())),
    );
    list
}

/// Emits `action` on `participant` through `sink`.
fn action_handler(
    sink: &EventSink,
    participant: &ParticipantId,
    action: ContactAction,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
    let sink = sink.clone();
    let participant_id = participant.clone();
    move |_, window, cx| {
        sink.emit(
            UiEventKind::ContactActionPressed { participant_id: participant_id.clone(), action },
            window,
            cx,
        );
    }
}

/// Label of a contact action.
pub fn action_label(action: ContactAction) -> SharedString {
    tr(match action {
        ContactAction::Accept => "moment.contact.accept",
        ContactAction::Reject => "moment.contact.reject",
        ContactAction::Block => "dock.contacts.block",
        ContactAction::Unblock => "dock.contacts.unblock",
        ContactAction::Remove => "dock.contacts.remove",
    })
}

/// A request card in the Contacts page: who asks with the short id line,
/// then Block (quiet), Decline, Reply (while the backend has no reply) and
/// Accept, the primary action, rightmost. Block stops them for good and
/// goes through the confirmation.
pub fn request_row(request: &Request, sink: &EventSink, cx: &App) -> AnyElement {
    let (row_id, from, accept, reject): (_, &Participant, AnyElement, AnyElement) = match request {
        Request::Moment(moment, from) => {
            let scoped = sink
                .scoped(Scope::Context(moment.context_id.clone()))
                .scoped(Scope::Moment(moment.id.clone()));
            let reject = scoped.clone();
            (
                domain_id("contacts-request", &moment.id),
                from,
                answer_button("accept", true, &from.display, cx)
                    .on_click(move |_, window, cx| {
                        scoped.emit(UiEventKind::ContactAnswered { accept: true }, window, cx);
                    })
                    .into_any_element(),
                answer_button("reject", false, &from.display, cx)
                    .on_click(move |_, window, cx| {
                        reject.emit(UiEventKind::ContactAnswered { accept: false }, window, cx);
                    })
                    .into_any_element(),
            )
        }
        Request::Link(from) => (
            domain_id("contacts-incoming", &from.id),
            from,
            answer_button("accept", true, &from.display, cx)
                .on_click(action_handler(sink, &from.id, ContactAction::Accept))
                .into_any_element(),
            answer_button("reject", false, &from.display, cx)
                .on_click(action_handler(sink, &from.id, ContactAction::Reject))
                .into_any_element(),
        ),
    };
    let name = ramflux_desktop_navigation::row::list_text(&from.display);
    let block = Button::new("block")
        .small()
        .design_quiet(cx)
        .design_label(tr("dock.contacts.request.block"))
        .accessibility_label(tr_args("dock.contacts.request.block_for", &[("name", &name)]))
        .on_click(action_handler(sink, &from.id, ContactAction::Block));
    request_card(
        row_id,
        RequestCard {
            name,
            id: from.id.as_str(),
            participant: Some(from),
            lines: Vec::new(),
            actions: vec![block.into_any_element(), reject, reply_button(cx), accept],
        },
        cx,
    )
}

/// What a request card shows: who asks, their id, extra lines (the note,
/// the held messages) and the answers in order.
pub struct RequestCard<'a> {
    /// Who asks, as listed.
    pub name: SharedString,
    /// Their id, shown only as the short id line.
    pub id: &'a str,
    /// The participant record, when the store has one (kind, name warning).
    pub participant: Option<&'a Participant>,
    /// Lines under the id (note, held messages), already built.
    pub lines: Vec<AnyElement>,
    /// The answers, left to right; the primary one last.
    pub actions: Vec<AnyElement>,
}

/// A request card: avatar, name, short id line, the extra lines and the
/// answers on the row's end.
pub fn request_card(row_id: gpui_kit::ElementId, card: RequestCard<'_>, cx: &App) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let RequestCard { name, id, participant, lines, actions } = card;
    let marks = participant.map(|p| status_marks("request", p, cx)).unwrap_or_default();
    h_flex()
        .id(row_id)
        .test_support()
        .gap(space(4.))
        .p(rem(20.0))
        .rounded(rem(palette.radius_card))
        .bg(palette.nav)
        .child(avatar(
            ramflux_desktop_navigation::row::initial(&name),
            ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
            cx,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(rem(palette.size_body)).child(name))
                .child(short_id_line("request-short-id", id, cx))
                .when(!marks.is_empty(), |col| {
                    col.child(h_flex().flex_wrap().gap_x(space(2.)).children(marks))
                })
                .children(lines),
        )
        .child(h_flex().flex_none().gap(space(2.)).children(actions))
        .into_any_element()
}

/// Reply on a request: shown as on the phones, disabled with the reason
/// while the backend cannot reply without accepting.
pub fn reply_button(cx: &App) -> AnyElement {
    crate::gate::gated(
        Button::new("reply")
            .small()
            .design_secondary(cx)
            .design_label(tr("sections.strangers.reply")),
        Some(crate::workspace::sections::directory::unavailable(
            ramflux_desktop_sdk::business::ContractGap::StrangerActions,
        )),
        cx,
    )
    .into_any_element()
}

fn answer_button(id: &'static str, accept: bool, name: &str, cx: &App) -> Button {
    let (label, spoken) = if accept {
        ("dock.contacts.request.accept", "dock.contacts.request.accept_for")
    } else {
        ("dock.contacts.request.decline", "dock.contacts.request.decline_for")
    };
    let button = Button::new(id)
        .small()
        .design_label(tr(label))
        .accessibility_label(tr_args(spoken, &[("name", name)]));
    if accept { button.design_primary(cx) } else { button.design_secondary(cx) }
}

/// The design's avatar of a directory row: a circle for a person, a
/// rounded square for an agent.
pub fn avatar(
    initial: SharedString,
    kind: ramflux_desktop_navigation::generated::catalog::AvatarKind,
    cx: &App,
) -> gpui_kit::Div {
    let palette = ramflux_desktop_navigation::palette(cx);
    let agent = matches!(kind, ramflux_desktop_navigation::generated::catalog::AvatarKind::Agent);
    div()
        .flex_none()
        .size(rem(40.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(if agent { rem(10.0) } else { rem(palette.radius_full) })
        .bg(if agent { palette.agent_av } else { palette.avatar_person })
        .text_color(if agent { palette.on_agent_av } else { palette.on_avatar_person })
        .font_semibold()
        .child(initial)
}

/// The short id line under a name: monospace, secondary colour, in the
/// account picker's `xxxx xxxx` format. Never the full id, no copy.
pub fn short_id_line(id: &'static str, principal: &str, cx: &App) -> AnyElement {
    let short = SharedString::from(crate::ids::short_id(principal));
    div()
        .id(id)
        .aria_label(short.clone())
        .test_support()
        .text_size(text_caption())
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(cx.theme().muted_foreground)
        .text_ltr()
        .child(short)
        .into_any_element()
}

/// The quiet marks of a party on the Contacts page, each only when it
/// says something: a name that could pass for another's (a short word; the
/// short id line tells the two apart), the kind as far as it is proven, and
/// the identity state when it is verified or changed. No status when the
/// identity was pinned automatically.
pub fn status_marks(prefix: &str, party: &Participant, cx: &App) -> Vec<AnyElement> {
    let mut marks = Vec::new();
    let warnings = &party.name_warnings;
    if warnings.any() {
        let word = tr(if warnings.confusable_with.is_none() {
            "identity.name.author_mixed"
        } else {
            "identity.name.author_similar"
        });
        marks.push(
            h_flex()
                .id(SharedString::from(format!("{prefix}-name-warning")))
                .aria_label(word.clone())
                .test_support()
                .gap(space(1.))
                .text_size(text_caption())
                .text_color(crate::tone::text(cx.theme().warning, cx))
                .child(Icon::new(IconName::TriangleAlert).xsmall())
                .child(word)
                .into_any_element(),
        );
    }
    if let Some(mark) =
        identity::kind_mark(SharedString::from(format!("{prefix}-kind")), party.kind_claim, cx)
    {
        marks.push(mark);
    }
    // No badge for an identity first seen on this device.
    if party.identity != IdentityState::Tofu {
        let label = i18n::identity_state(party.identity);
        let color = match party.identity {
            IdentityState::Verified => cx.theme().success,
            _ => crate::tone::text(cx.theme().warning, cx),
        };
        marks.push(
            div()
                .id(SharedString::from(format!("{prefix}-identity")))
                .role(gpui_kit::Role::Status)
                .aria_label(label.clone())
                .test_support()
                .text_size(text_caption())
                .text_color(color)
                .child(label)
                .into_any_element(),
        );
    }
    marks
}

fn rem(px: f32) -> gpui_kit::Rems {
    gpui_kit::rems(px / 15.0)
}

/// The actions menu of an accepted contact: Block and Remove (both through
/// the confirmation).
pub fn actions_menu(contact: &Participant, sink: &EventSink) -> impl IntoElement + use<> {
    let menu_sink = sink.clone();
    let id = contact.id.clone();
    Button::new("contact-actions")
        .ghost()
        .xsmall()
        .icon(IconName::Ellipsis)
        .accessibility_label(tr_args("dock.contacts.actions_for", &[("name", &contact.display)]))
        .dropdown_menu(move |menu, _, _| {
            let item = |action: ContactAction| {
                let handler = action_handler(&menu_sink, &id, action);
                match action {
                    // The entry point of a destructive action reads as one
                    // (D-7): Remove in the danger colour, under the separator.
                    ContactAction::Remove => {
                        let label = tr("dock.contacts.remove_contact");
                        PopupMenuItem::element(move |_, cx| {
                            div()
                                .id("contact-remove-item")
                                // The kit gives a custom item no name of its
                                // own: the label is carried here.
                                .test_support()
                                .aria_label(label.clone())
                                .text_color(cx.theme().danger)
                                .child(label.clone())
                        })
                        .on_click(handler)
                    }
                    other => PopupMenuItem::new(action_label(other)).on_click(handler),
                }
            };
            menu.item(item(ContactAction::Block)).separator().item(item(ContactAction::Remove))
        })
}

/// A button handler.
pub type Click = Box<dyn Fn(&gpui_kit::ClickEvent, &mut Window, &mut App)>;

/// A contact with its identity state (a warning and Review while a change
/// waits), Message once accepted, and the actions menu.
pub fn contact_row(
    contact: &Participant,
    sink: &EventSink,
    on_message: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    request: Option<super::requests::Outgoing>,
    cx: &App,
) -> AnyElement {
    let unreachable = (contact.reachable == Some(false))
        .then(|| tr_args("dock.contacts.unreachable_reason", &[("name", &contact.display)]));
    let message = (contact.link_state() == ContactLink::Accepted).then(|| {
        crate::gate::gated(
            Button::new("message")
                .xsmall()
                .design_secondary(cx)
                .design_label(tr("dock.contacts.message"))
                .accessibility_label(tr_args(
                    "dock.contacts.message_to",
                    &[("name", &contact.display)],
                ))
                .on_click(on_message),
            unreachable,
            cx,
        )
    });
    let color = match contact.identity {
        IdentityState::Verified => cx.theme().success,
        IdentityState::Tofu => cx.theme().muted_foreground,
        IdentityState::Changed => crate::tone::text(cx.theme().warning, cx),
    };
    // No badge for an identity first seen on this device.
    let status =
        (contact.identity != IdentityState::Tofu).then(|| i18n::identity_state(contact.identity));
    let review = contact.identity.is_changed().then(|| {
        let (sink, participant_id) = (sink.clone(), contact.id.clone());
        Button::new("contact-review")
            .xsmall()
            .design_secondary(cx)
            .design_label(tr("identity.changed.review"))
            .on_click(move |_, window, cx| {
                sink.emit(
                    UiEventKind::ReviewIdentityPressed { participant_id: participant_id.clone() },
                    window,
                    cx,
                );
            })
    });
    v_flex()
        .id(domain_id("contacts", &contact.id))
        .test_support()
        .px(space(3.))
        .py(space(1.))
        .gap(space(1.))
        .child(
            h_flex()
                .gap(space(2.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(text_secondary())
                        .font_medium()
                        .child(contact.display.clone()),
                )
                .children(review)
                .children(message)
                .child(actions_menu(contact, sink)),
        )
        // Advisory: a name that could pass for another's, with the id.
        .children(identity::name_warning("contact-name-warning", contact, cx))
        .child(
            h_flex()
                .flex_wrap()
                .gap_x(space(1.))
                .text_size(text_caption())
                .children(status.map(|status| {
                    div()
                        .id("contact-identity")
                        .role(gpui_kit::Role::Status)
                        .aria_label(status.clone())
                        .test_support()
                        .text_color(color)
                        .child(status)
                }))
                // The kind and how far it is proven, on the trust line (the
                // name keeps its room).
                .when_some(
                    identity::kind_mark("contact-kind", contact.kind_claim, cx),
                    |line, mark| {
                        line.child(div().text_color(cx.theme().muted_foreground).child("·"))
                            .child(mark)
                    },
                )
                .when_some(trust_line(contact), |line, trust| {
                    line.child(div().text_color(cx.theme().muted_foreground).child("·")).child(
                        div()
                            .id("contact-trust")
                            .aria_label(trust.clone())
                            .test_support()
                            .text_color(cx.theme().muted_foreground)
                            .child(trust),
                    )
                }),
        )
        // A named contact keeps its full id in sight, on its own line (the
        // name warning already carries it when there is one).
        .when(contact.named() && !contact.name_warnings.any(), |col| {
            col.child(identity::principal_id("contact-id", &contact.id, cx))
        })
        // This account's own request, while they have not accepted it:
        // quiet text, not a warning (waiting or declined is not a fault).
        .when_some(request, |col, request| {
            let send_again = request.send_again.then(|| {
                let sink = sink.clone();
                let participant_id = contact.id.clone();
                Button::new("contact-request-again")
                    .xsmall()
                    .ghost()
                    .label(tr("dock.contacts.request.send_again"))
                    .accessibility_label(tr_args(
                        "dock.contacts.request.send_again_for",
                        &[("name", &contact.display)],
                    ))
                    .on_click(move |_, window, cx| {
                        sink.emit(
                            UiEventKind::AddContactRequested {
                                participant_id: participant_id.clone(),
                            },
                            window,
                            cx,
                        );
                    })
            });
            col.child(
                h_flex()
                    .gap(space(2.))
                    .child(
                        div()
                            .id("contact-request")
                            .aria_label(request.note.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(request.note),
                    )
                    .children(send_again),
            )
        })
        .when_some(contact.root_source, |col, source| {
            let label = root_label(source);
            let color = if source.is_provisional() {
                cx.theme().warning
            } else {
                cx.theme().muted_foreground
            };
            col.child(
                div()
                    .id("contact-root")
                    .aria_label(label.clone())
                    .test_support()
                    .text_size(text_caption())
                    .text_color(color)
                    .child(label),
            )
        })
        .into_any_element()
}

/// Where the contact's identity came from, as the row says it.
pub fn root_label(source: RootSource) -> SharedString {
    tr(match source {
        RootSource::Lookup => "dock.contacts.root.lookup",
        RootSource::Card => "dock.contacts.root.card",
        RootSource::Verified => "dock.contacts.root.verified",
    })
}

/// Reachability, as far as the daemon reported it: "Reachable", "Not
/// reachable yet"; `None` when not known. The kind is the row's kind mark.
pub fn trust_line(contact: &Participant) -> Option<SharedString> {
    contact.reachable.map(|reachable| {
        tr(if reachable { "dock.contacts.reachable" } else { "dock.contacts.unreachable" })
    })
}

/// A blocked participant with Unblock and Remove.
pub fn blocked_row(contact: &Participant, sink: &EventSink, cx: &App) -> AnyElement {
    h_flex()
        .id(domain_id("contacts-blocked", &contact.id))
        .test_support()
        .gap(space(2.))
        .px(space(3.))
        .py(space(1.))
        .child(Icon::new(IconName::CircleX).small().text_color(cx.theme().muted_foreground))
        .child(div().flex_1().min_w_0().text_size(text_secondary()).child(contact.display.clone()))
        .child(
            Button::new("unblock")
                .xsmall()
                .design_secondary(cx)
                .design_label(action_label(ContactAction::Unblock))
                .on_click(action_handler(sink, &contact.id, ContactAction::Unblock)),
        )
        .child(
            Button::new("remove")
                .xsmall()
                .ghost()
                .label(action_label(ContactAction::Remove))
                .on_click(action_handler(sink, &contact.id, ContactAction::Remove)),
        )
        .into_any_element()
}
