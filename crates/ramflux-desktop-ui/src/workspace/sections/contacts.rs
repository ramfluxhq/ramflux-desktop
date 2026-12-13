// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The contact directory (design F02–F14, states F28–F30): this account's
//! contacts, searchable; the way into the strangers area while requests
//! wait; and Add contact. Its people page is the one list of requests and
//! contacts (one set of answers per request, one row per contact with its
//! short id line, and Review while an identity change waits); trust is
//! automatic, so no safety number and no "not verified" status is shown
//! here.
//!
//! Choosing a contact shows its profile ([`super::contact_profile`]). A
//! blocked participant is not a contact and is listed only in the contacts
//! dock's blocked section.

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{Selectable as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, IntoElement, Render, SharedString,
    Subscription, Window, div,
};
use ramflux_desktop_core::{
    ContactLink, ListState, Listing, Participant, ParticipantId, ParticipantKind, Store,
    UiEventKind, methods, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::generated::catalog;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::directory::{self, Search, StateKeys};
use crate::actions::{NextConversation, PreviousConversation};
use crate::app::{StoreEvent, StoreHandle};
use crate::i18n::{self, tr, tr_args};
use crate::style::DesignButton as _;
use crate::workspace::docks::contacts::{requests, rows};

/// What the directory reports to the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactsDirectoryEvent {
    /// Show this contact's profile.
    Selected(ParticipantId),
    /// Open the add-contact field.
    AddContact,
    /// Open the strangers area.
    Strangers,
    /// Show the people table (no contact chosen).
    People,
    /// Open the groups section.
    Groups,
    /// Message pressed on a contact: show the chat with them.
    Message(ParticipantId),
}

/// The contact directory's view state.
pub struct ContactsDirectory {
    store: Entity<StoreHandle>,
    sink: crate::bubble::EventSink,
    search: Search,
    selected: Option<ParticipantId>,
    failure_mark: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ContactsDirectoryEvent> for ContactsDirectory {}

/// Avatar shape of a participant kind: the AI marker only for an agent
/// (a kind the SDK verified); anyone else is drawn as a person.
pub(crate) fn avatar_kind(kind: ParticipantKind) -> catalog::AvatarKind {
    match kind {
        ParticipantKind::Agent => catalog::AvatarKind::Agent,
        _ => catalog::AvatarKind::Person,
    }
}

impl ContactsDirectory {
    /// A directory over the rendered account's store.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: crate::bubble::EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = Search::new("sections.contacts.search", window, cx);
        let subscriptions = vec![
            cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
                if let StoreEvent::Changed(changes) = event {
                    let store = store.read(cx).store();
                    if changes.is_reset()
                        || (changes.participants().next().is_some()
                            && store.failures_total() == this.failure_mark)
                    {
                        this.failure_mark = store.failures_total();
                    }
                    if changes.touches_docks() || changes.touches_status() {
                        cx.notify();
                    }
                }
            }),
            cx.subscribe(search.input(), |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.search.active = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.pick_active(cx),
                _ => {}
            }),
        ];
        let failure_mark = store.read(cx).store().failures_total();
        Self { store, sink, search, selected: None, failure_mark, _subscriptions: subscriptions }
    }

    /// Marks the shown contact (from the workspace).
    pub fn set_selected(&mut self, id: Option<ParticipantId>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            cx.notify();
        }
    }

    /// Focuses the search field.
    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search.focus(window, cx);
    }

    fn entries<'a>(&self, store: &'a Store, cx: &App) -> Vec<&'a Participant> {
        let query = self.search.query(cx);
        let mut contacts: Vec<&Participant> = selectors::contacts(store)
            .into_iter()
            .filter(|p| directory::matches(&query, &[&p.display, p.id.as_str()]))
            .collect();
        contacts.sort_by_key(|p| p.display.to_lowercase());
        contacts
    }

    /// The contact ids in display order (keyboard and tests).
    pub fn entry_ids(&self, cx: &App) -> Vec<ParticipantId> {
        let store = self.store.read(cx).store();
        self.entries(store, cx).into_iter().map(|p| p.id.clone()).collect()
    }

    fn pick_active(&mut self, cx: &mut Context<Self>) {
        let ids = self.entry_ids(cx);
        if let Some(id) = ids.get(self.search.active.min(ids.len().saturating_sub(1))) {
            cx.emit(ContactsDirectoryEvent::Selected(id.clone()));
        }
    }

    fn step(&mut self, step: isize, cx: &mut Context<Self>) {
        let len = self.entry_ids(cx).len();
        self.search.step(step, len);
        cx.notify();
    }

    fn failure(&self, store: &Store) -> Option<SharedString> {
        store
            .failures_since(self.failure_mark)
            .iter()
            .rev()
            .find(|failure| failure.method == "contact.list")
            .map(|failure| i18n::backend_text(&failure.message))
    }
}

impl ContactsDirectory {
    /// The people page shown in the detail pane while no contact is chosen
    /// (design board 07): the one list of requests and contacts on this
    /// page. Requests first (pending strangers, incoming links, the
    /// auto-accept setting), each with Block, Decline, Reply and Accept;
    /// then every contact with its short id line, Message, View profile and
    /// a menu with Block and Remove contact.
    pub fn detail(
        &mut self,
        tools: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ramflux_desktop_navigation::palette(cx);
        let cursor_row = self.search.cursor(window, cx);
        let this = cx.weak_entity();
        let store = self.store.read(cx).store();
        let entries = self.entries(store, cx);
        let list = ListState::of(store.is_listed(Listing::Contacts), entries.is_empty());
        let filtered = !self.search.query(cx).is_empty();
        let contacts: Vec<(Participant, Option<requests::Outgoing>)> =
            entries.iter().map(|p| ((*p).clone(), requests::outgoing(store, p))).collect();
        let answer_reason = requests::reason(store);
        let pending: Vec<AnyElement> = super::strangers::pending(store)
            .into_iter()
            .map(|request| {
                requests::pending_row(
                    request,
                    store.participant(&request.peer),
                    &self.sink,
                    answer_reason.as_ref(),
                    cx,
                )
            })
            .collect();
        let links = rows::requests(store);
        // Answers to incoming links are local when requests cannot travel.
        let local_answers = crate::gate::reason(store, methods::CONTACT_REQUEST).is_some()
            && links.iter().any(|r| matches!(r, rows::Request::Link(_)));
        let links: Vec<AnyElement> =
            links.iter().map(|r| rows::request_row(r, &self.sink, cx)).collect();
        let read_error = requests::read_error(store, cx);
        let floors = requests::floors_notice(store, &self.sink, cx);
        let policy = store
            .request_policy()
            .is_some()
            .then(|| requests::policy_switch(store, &self.sink, cx));
        let reach =
            store.account_reach().is_some().then(|| requests::reach_switch(store, &self.sink, cx));
        let request_count = pending.len() + links.len();
        let state = if filtered && list != ListState::Loading && contacts.is_empty() {
            Some(
                div()
                    .id("contacts-no-match")
                    .test_support()
                    .py(space(2.))
                    .text_size(text_secondary())
                    .text_color(palette.secondary)
                    .child(tr("sections.no_match"))
                    .into_any_element(),
            )
        } else {
            directory::state(
                directory::StateSpec {
                    id: "contacts-state",
                    list,
                    status: store.source_status(),
                    failure: self.failure(store),
                    keys: StateKeys {
                        loading: "sections.contacts.loading",
                        offline: "sections.contacts.offline",
                        failed: "sections.contacts.failed",
                        empty: "sections.contacts.empty",
                        empty_help: "sections.contacts.empty_help",
                    },
                    action: None,
                },
                cx,
            )
        };
        let add_reason = crate::gate::reason(store, methods::CONTACT_ADD);
        let rem = |px: f32| gpui_kit::rems(px / 15.0);
        let section_title = |text: SharedString| {
            div().pt(space(2.)).text_size(rem(palette.size_subheading)).child(text)
        };
        let show_requests = request_count > 0
            || policy.is_some()
            || reach.is_some()
            || read_error.is_some()
            || floors.is_some();
        let requests_block = show_requests.then(|| {
            v_flex()
                .id("contacts-strangers-table")
                .test_support()
                .gap(space(3.))
                .child(section_title(if request_count > 0 {
                    tr_args(
                        "sections.contacts.strangers_count",
                        &[("count", &request_count.to_string())],
                    )
                } else {
                    tr("dock.contacts.requests")
                }))
                .children(read_error)
                .children(floors)
                .children(pending)
                .children(links)
                .when(local_answers, |col| {
                    col.child(
                        div()
                            .id("contacts-requests-local")
                            .test_support()
                            .text_size(text_caption())
                            .text_color(palette.secondary)
                            .child(tr("dock.contacts.requests_local")),
                    )
                })
                .children(policy)
                .children(reach)
        });
        let rows: Vec<AnyElement> = contacts
            .iter()
            .take(directory::ROW_LIMIT)
            .enumerate()
            .map(|(ix, (contact, outgoing))| {
                // The search field's Up/Down cursor (Enter opens the profile).
                let cursor = cursor_row == Some(ix);
                contact_row(contact, outgoing.as_ref(), cursor, &self.sink, &this, cx)
            })
            .collect();
        let table = v_flex()
            .id("contacts-table")
            .test_support()
            .role(gpui_kit::Role::List)
            .aria_label(tr("sections.contacts.list"))
            .children(rows);
        v_flex()
            .id("contacts-people")
            .test_support()
            .size_full()
            // The design's page header.
            .child(crate::page_header::page_header(
                tr("sections.contacts.people"),
                ramflux_desktop_navigation::scale::style::subheading(),
                tr("sections.contacts.people_help"),
                None,
                h_flex().gap(space(3.)).children(tools).child(crate::gate::gated(
                    Button::new("contacts-add-detail")
                        .small()
                        .ghost()
                        .label(tr("sections.contacts.add"))
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(ContactsDirectoryEvent::AddContact)),
                        ),
                    add_reason,
                    cx,
                )),
                palette,
            ))
            .child(
                v_flex()
                    .id("contacts-people-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(rem(32.0))
                    .py(rem(24.0))
                    .gap(space(4.))
                    .children(requests_block)
                    .child(section_title(tr("sections.contacts.all")))
                    .children(state)
                    .child(table),
            )
            .into_any_element()
    }
}

/// One contact on the people page: the name, the short id line (two
/// contacts can share a name; the full id is on the profile), the marks
/// that say something (a look-alike name, the kind, a changed identity,
/// this account's own request still waiting), then Message, View profile
/// and the menu with Block and Remove contact.
fn contact_row(
    contact: &Participant,
    outgoing: Option<&requests::Outgoing>,
    cursor: bool,
    sink: &crate::bubble::EventSink,
    this: &gpui_kit::WeakEntity<ContactsDirectory>,
    cx: &App,
) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let rem = |px: f32| gpui_kit::rems(px / 15.0);
    let id = contact.id.clone();
    let name = ramflux_desktop_navigation::row::list_text(&contact.display);
    let emit = |event: ContactsDirectoryEvent| {
        let this = this.clone();
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            this.update(cx, |_, cx| cx.emit(event.clone())).ok();
        }
    };
    let unreachable = (contact.reachable == Some(false))
        .then(|| tr_args("dock.contacts.unreachable_reason", &[("name", &contact.display)]));
    let message = (contact.link_state() == ContactLink::Accepted).then(|| {
        crate::gate::gated(
            Button::new("message")
                .small()
                .design_secondary(cx)
                .design_label(tr("dock.contacts.message"))
                .accessibility_label(tr_args("dock.contacts.message_to", &[("name", &name)]))
                .on_click(emit(ContactsDirectoryEvent::Message(id.clone()))),
            unreachable,
            cx,
        )
    });
    // A changed identity is reviewed in the identity change sheet.
    let review = contact.identity.is_changed().then(|| {
        let (sink, participant_id) = (sink.clone(), contact.id.clone());
        Button::new("contact-review")
            .small()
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
    let mut marks = rows::status_marks("contact", contact, cx);
    // Said while Message cannot work yet.
    if contact.reachable == Some(false) {
        let label = tr("dock.contacts.unreachable");
        marks.push(
            div()
                .id("contact-reachable")
                .aria_label(label.clone())
                .test_support()
                .text_size(text_caption())
                .text_color(palette.secondary)
                .child(label)
                .into_any_element(),
        );
    }
    // This account's own request, while they have not accepted it: quiet
    // text, not a warning (waiting or declined is not a fault).
    let request = outgoing.map(|request| {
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
                        UiEventKind::AddContactRequested { participant_id: participant_id.clone() },
                        window,
                        cx,
                    );
                })
        });
        h_flex()
            .gap(space(2.))
            .child(
                div()
                    .id("contact-request")
                    .aria_label(request.note.clone())
                    .test_support()
                    .min_w_0()
                    .text_size(text_caption())
                    .text_color(palette.secondary)
                    .child(request.note.clone()),
            )
            .children(send_again)
    });
    // A looked-up identity is provisional until their card confirms it.
    let provisional = contact.root_source.filter(|source| source.is_provisional()).map(|source| {
        let label = rows::root_label(source);
        div()
            .id("contact-root")
            .aria_label(label.clone())
            .test_support()
            .text_size(text_caption())
            .text_color(crate::tone::text(palette.warning, cx))
            .child(label)
    });
    h_flex()
        .id(crate::ids::domain_id("contacts", &contact.id))
        .role(gpui_kit::Role::ListItem)
        .aria_selected(cursor)
        .test_support()
        .gap(space(4.))
        .px(space(2.))
        .rounded(rem(palette.radius_sm))
        .when(cursor, |row| row.bg(palette.selected))
        .py(rem(16.0))
        .border_b_1()
        .border_color(palette.line)
        .child(rows::avatar(
            ramflux_desktop_navigation::row::initial(&name),
            avatar_kind(contact.kind),
            cx,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(rem(palette.size_body)).child(name.clone()))
                .child(rows::short_id_line("contact-short-id", contact.id.as_str(), cx))
                .when(!marks.is_empty(), |col| {
                    col.child(h_flex().flex_wrap().gap_x(space(2.)).children(marks))
                })
                .children(provisional)
                .children(request),
        )
        .child(
            h_flex()
                .flex_none()
                .gap(space(2.))
                .children(review)
                .children(message)
                .child(
                    Button::new(SharedString::from(format!("contacts-view-{id}")))
                        .small()
                        .design_secondary(cx)
                        .design_label(tr("sections.contacts.view_profile"))
                        .accessibility_label(tr_args(
                            "sections.contacts.view_profile_for",
                            &[("name", name.as_ref())],
                        ))
                        .on_click(emit(ContactsDirectoryEvent::Selected(id.clone()))),
                )
                .child(rows::actions_menu(contact, sink)),
        )
        .into_any_element()
}

impl Render for ContactsDirectory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Design board 07: the list pane holds the categories (people,
        // strangers, groups); the people table is the detail pane.
        let (contacts, strangers, groups, add_reason, people) = {
            let store = self.store.read(cx).store();
            (
                selectors::contacts(store).len(),
                super::strangers::pending(store).len(),
                store
                    .contexts()
                    .filter(|c| c.kind == ramflux_desktop_core::ContextKind::Group)
                    .count(),
                crate::gate::reason(store, methods::CONTACT_ADD),
                self.selected.is_none(),
            )
        };
        let palette = ramflux_desktop_navigation::palette(cx);
        let add = crate::gate::gated(
            Button::new("contacts-add")
                .small()
                .ghost()
                .icon(IconName::Plus)
                .accessibility_label(tr("sections.contacts.add"))
                .tooltip(tr("sections.contacts.add"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ContactsDirectoryEvent::AddContact))),
            add_reason,
            cx,
        );
        let category = |id: &'static str,
                        key: &'static str,
                        detail: SharedString,
                        selected: bool,
                        event: ContactsDirectoryEvent| {
            let row = ramflux_desktop_navigation::row::Row::new(tr(key), detail);
            Button::new(id)
                .custom(crate::style::list_row_variant(selected, cx))
                .relative()
                .w_full()
                .h(gpui_kit::rems(ramflux_desktop_navigation::theme::ROW_REM))
                .px(space(3.))
                .rounded(gpui_kit::px(palette.radius_md))
                .border_1()
                .border_color(crate::style::list_row_border(selected, cx))
                .selected(selected)
                .toggled(selected)
                .when(selected, |btn| {
                    btn.child(
                        div()
                            .absolute()
                            .inset_start(gpui_kit::px(0.0))
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .child(crate::style::active_bar(28.0, cx)),
                    )
                })
                .accessibility_label(tr(key))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
                .child(
                    v_flex()
                        .w_full()
                        .child(
                            div()
                                .text_size(gpui_kit::rems(palette.size_body / 15.0))
                                .font_weight(if selected {
                                    gpui_kit::FontWeight::SEMIBOLD
                                } else {
                                    gpui_kit::FontWeight::MEDIUM
                                })
                                .child(row.title),
                        )
                        .child(
                            div()
                                .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                                .text_color(if selected {
                                    palette.text.opacity(0.76)
                                } else {
                                    palette.secondary
                                })
                                .child(row.preview),
                        ),
                )
        };
        v_flex()
            .id("contact-directory")
            .test_support()
            .key_context("ConversationList")
            .on_action(cx.listener(|this, _: &NextConversation, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousConversation, _, cx| this.step(-1, cx)))
            .size_full()
            .min_w_0()
            .bg(palette.nav)
            .border_end_1()
            .border_color(palette.line)
            .px(space(3.))
            .pt(gpui_kit::rems(24.0 / 15.0))
            .gap(space(4.))
            .child(directory::header(tr("navigation.contacts"), h_flex().child(add), cx))
            .child(self.search.field("contacts-search", tr("sections.contacts.search"), cx))
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(category(
                        "contacts-people-entry",
                        "sections.contacts.people",
                        tr_args(
                            "sections.contacts.people_count",
                            &[("count", &contacts.to_string())],
                        ),
                        people,
                        ContactsDirectoryEvent::People,
                    ))
                    // Shown only while someone waits for an answer.
                    .children((strangers > 0).then(|| {
                        category(
                            "contacts-strangers",
                            "navigation.strangers",
                            tr_args(
                                "navigation.strangers_detail",
                                &[("count", &strangers.to_string())],
                            ),
                            false,
                            ContactsDirectoryEvent::Strangers,
                        )
                    }))
                    .child(category(
                        "contacts-groups-entry",
                        "navigation.groups",
                        tr_args(
                            "sections.contacts.groups_count",
                            &[("count", &groups.to_string())],
                        ),
                        false,
                        ContactsDirectoryEvent::Groups,
                    )),
            )
    }
}
