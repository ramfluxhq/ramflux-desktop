// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Full account-scoped conversation list. Store changes own its snapshot;
//! the retained input owns search, and the Kit virtual list owns scrolling.

use crate::actions::{NextConversation, PreviousConversation};
use crate::app::{ChangeSet, StoreEvent, StoreHandle};
use crate::i18n::{self, tr, tr_args};
use crate::ids::domain_id;
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, VirtualListScrollHandle,
    v_flex, v_virtual_list,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, EventEmitter, Focusable, IntoElement, Pixels, Render, ScrollStrategy,
    SharedString, Size, Subscription, Window, div, px, size,
};
use ramflux_desktop_core::projection::conversations::{
    ConversationRow, Preview, is_visible, row, strangers,
};
use ramflux_desktop_core::{
    ContactLink, ContextId, ContextKind, Listing, ParticipantId, ParticipantKind, Store, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, back_icon, forward_icon, h_flex};
use ramflux_desktop_navigation::scale::{space, text_secondary};
use ramflux_desktop_navigation::{
    row::{AvatarKind, Row},
    theme,
};
use std::rc::Rc;

/// Reported to the workspace; navigation never submits business effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextStackEvent {
    /// Select an existing conversation.
    Selected(ContextId),
    /// Open the account's built-in personal encrypted Notepad (`conversation.notepad.get`).
    OpenNotepad,
    /// Start a conversation with a contact.
    NewConversation(ParticipantId),
    /// Open the add-contact field.
    AddContact,
    /// Open the new-group form.
    NewGroup,
    /// Open incoming requests without accepting anybody.
    Strangers,
    /// Pin or unpin a conversation or group (`conversation.pin` / `group.pin`).
    Pin {
        /// Target context.
        context_id: ContextId,
        /// Desired pinned state.
        pinned: bool,
    },
    /// Archive or unarchive a conversation or group.
    Archive {
        /// Target context.
        context_id: ContextId,
        /// Desired archived state.
        archived: bool,
    },
    /// Hide a conversation or group without deleting history.
    Hide {
        /// Target context.
        context_id: ContextId,
    },
    /// Delete a conversation or group locally after confirmation (`conversation.purge` / `group.purge`).
    Purge {
        /// Target context.
        context_id: ContextId,
    },
}

/// Which source conversations are shown by a workspace section.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListFilter {
    /// Every conversation, including unpinned ones.
    #[default]
    Messages,
    /// Groups only.
    Groups,
}

struct Entry {
    id: ContextId,
    at: Option<ramflux_desktop_core::Timestamp>,
    title: SharedString,
    preview: SharedString,
    time: SharedString,
    kind: AvatarKind,
    is_notepad: bool,
    pinned: bool,
    pin_order: Option<i64>,
    muted: bool,
    archived: bool,
    needs_me: usize,
    unread: u32,
    /// The peer of a direct conversation has an identity change that waits.
    identity_changed: bool,
    /// Cached local PNG path for the peer or group avatar, if ready.
    avatar_path: Option<String>,
}

/// Retained full-list state. The historical name keeps keyboard/API callers stable.
pub struct ContextStack {
    search: super::context_search::Index,
    store: Entity<StoreHandle>,
    current: Option<ContextId>,
    query: Entity<InputState>,
    rows: Rc<Vec<Rc<Entry>>>,
    filter: ListFilter,
    active: usize,
    sizes: Rc<Vec<Size<Pixels>>>,
    row_height: Pixels,
    projected: usize,
    query_invalid: bool,
    /// Whether the list currently shows the Archived sub-view (`archived && !hidden`).
    showing_archived: bool,
    scroll: VirtualListScrollHandle,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<ContextStackEvent> for ContextStack {}

impl ContextStack {
    /// Creates the search input once and subscribes to the active account store.
    pub fn new(store: Entity<StoreHandle>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The placeholder follows a language switch like every other field.
        let query = i18n::localized_input("navigation.search", window, cx, |input| input);
        let subscriptions = vec![
            // Rows keep translated text (previews of empty conversations,
            // the task lines): a language switch builds them again.
            crate::i18n::on_locale_switch(cx, |this, cx| this.refresh(cx)),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                if let StoreEvent::Changed(changes) = event {
                    if changes.is_reset() {
                        this.query.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    if !changes.is_domain_empty() {
                        this.update_rows(changes, cx);
                    }
                }
            }),
            cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    this.active = 0;
                    this.refresh(cx);
                }
                InputEvent::PressEnter { .. } => this.select_active(cx),
                _ => {}
            }),
        ];
        let mut search = super::context_search::Index::default();
        search.reset(store.read(cx).store());
        let mut list = Self {
            search,
            store,
            current: None,
            query,
            rows: Rc::new(Vec::new()),
            filter: ListFilter::Messages,
            active: 0,
            sizes: Rc::new(Vec::new()),
            row_height: window.rem_size() * theme::ROW_REM,
            projected: 0,
            query_invalid: false,
            showing_archived: false,
            scroll: VirtualListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        list.refresh(cx);
        list
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let active = self.rows.get(self.active).map(|row| row.id.clone());
        let handle = self.store.read(cx);
        self.query_invalid = self.query.read(cx).value().len()
            > ramflux_desktop_core::projection::conversations::QUERY_LIMIT;
        let rows = entries(
            handle.store(),
            &self.query.read(cx).value(),
            self.filter,
            self.showing_archived,
            &self.search,
        );
        self.rows = Rc::new(rows);
        self.projected += self.rows.len();
        self.finish_refresh(active, cx);
    }

    fn update_rows(&mut self, changes: &ChangeSet, cx: &mut Context<Self>) {
        let store = self.store.read(cx).store();
        let Some(ids) = changes.directory_contexts(store) else {
            self.search.reset(store);
            self.refresh(cx);
            return;
        };
        self.search.prune(store);
        self.search.apply(store, changes);
        if ids.is_empty() {
            cx.notify();
            return;
        }
        let active = self.rows.get(self.active).map(|row| row.id.clone());
        let query = self.query.read(cx).value().trim().to_lowercase();
        let rows = Rc::make_mut(&mut self.rows);
        for id in ids {
            rows.retain(|entry| entry.id != id);
            if self.query_invalid || !is_visible(store) {
                continue;
            }
            let Some(context) = store.context(&id) else {
                continue;
            };
            let visible_in_bucket = (!context.hidden && context.archived == self.showing_archived)
                || (!query.is_empty() && !self.showing_archived && context.is_notepad());
            if !visible_in_bucket {
                continue;
            }
            if !self.search.matches(&id, &query) {
                continue;
            }
            if let Some(entry) =
                entry(store, row(store, context, context.last_activity), self.filter)
            {
                self.projected += 1;
                let ix = rows
                    .binary_search_by(|existing| order(existing, &entry))
                    .unwrap_or_else(|ix| ix);
                rows.insert(ix, Rc::new(entry));
            }
        }
        self.finish_refresh(active, cx);
    }

    fn finish_refresh(&mut self, active: Option<ContextId>, cx: &mut Context<Self>) {
        self.active = active
            .and_then(|id| self.rows.iter().position(|row| row.id == id))
            .unwrap_or(self.active)
            .min(self.rows.len().saturating_sub(1));
        if self.sizes.len() != self.rows.len() {
            self.sizes = Rc::new(vec![size(px(0.), self.row_height); self.rows.len()]);
        }
        cx.notify();
    }

    /// Number of row projections performed since this list was created.
    /// Used to check that a source delta does not rebuild untouched rows.
    pub fn projected_rows(&self) -> usize {
        self.projected
    }

    /// Number of source documents normalized; typing a query does not change it.
    pub fn search_builds(&self) -> usize {
        self.search.builds
    }

    /// Marks selection without changing unread state or submitting a request.
    pub fn set_current(&mut self, current: Option<ContextId>, cx: &mut Context<Self>) {
        self.current = current;
        if let Some(ix) = self.rows.iter().position(|row| Some(&row.id) == self.current.as_ref()) {
            self.active = ix;
        }
        cx.notify();
    }

    /// Rebuilds the projected conversation rows against the current locale and store.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.refresh(cx);
    }

    /// Whether the list currently shows the Archived sub-view.
    pub fn is_showing_archived(&self) -> bool {
        self.showing_archived
    }

    /// Switches between the primary conversation list and the Archived sub-view.
    pub fn set_showing_archived(&mut self, archived: bool, cx: &mut Context<Self>) {
        if self.showing_archived != archived {
            self.showing_archived = archived;
            self.active = 0;
            self.refresh(cx);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    /// Selects a navigation section and resets its local scroll/keyboard cursor.
    pub fn set_filter(&mut self, filter: ListFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.showing_archived = false;
        self.active = 0;
        self.refresh(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    /// Focuses the retained search field from the window command.
    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.query.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Current visible IDs in the same order as keyboard navigation.
    pub fn entry_ids(&self, _: &Store) -> Vec<ContextId> {
        self.rows.iter().map(|row| row.id.clone()).collect()
    }

    fn select_active(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(self.active) {
            cx.emit(ContextStackEvent::Selected(row.id.clone()));
        }
    }

    fn move_cursor(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.active = if next {
            (self.active + 1).min(self.rows.len() - 1)
        } else {
            self.active.saturating_sub(1)
        };
        self.scroll.scroll_to_item(self.active, ScrollStrategy::Center);
        self.focus_search(window, cx);
        cx.notify();
    }
}

fn entries(
    store: &Store,
    query: &str,
    filter: ListFilter,
    archived_bucket: bool,
    search: &super::context_search::Index,
) -> Vec<Rc<Entry>> {
    if query.len() > ramflux_desktop_core::projection::conversations::QUERY_LIMIT
        || !is_visible(store)
    {
        return Vec::new();
    }
    let query = query.trim().to_lowercase();
    let mut entries: Vec<_> = store
        .contexts()
        .filter(|context| {
            let visible_in_bucket = (!context.hidden && context.archived == archived_bucket)
                || (!query.is_empty() && !archived_bucket && context.is_notepad());
            visible_in_bucket && search.matches(&context.id, &query)
        })
        .filter_map(|context| {
            entry(store, row(store, context, context.last_activity), filter).map(Rc::new)
        })
        .collect();
    entries.sort_by(|a, b| order(a, b));
    entries
}

fn count_archived_for_filter(store: &Store, filter: ListFilter) -> usize {
    if !is_visible(store) {
        return 0;
    }
    store
        .contexts()
        .filter(|context| {
            context.archived
                && !context.hidden
                && (filter != ListFilter::Groups
                    || matches!(context.kind, ContextKind::Group | ContextKind::MlsGroup))
        })
        .count()
}

fn order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    b.pinned
        .cmp(&a.pinned)
        .then_with(|| match (a.pinned, a.pin_order, b.pin_order) {
            (true, Some(ao), Some(bo)) => ao.cmp(&bo),
            _ => std::cmp::Ordering::Equal,
        })
        .then_with(|| b.at.cmp(&a.at))
        .then_with(|| a.id.cmp(&b.id))
}

fn entry(store: &Store, row: ConversationRow<'_>, filter: ListFilter) -> Option<Entry> {
    if filter == ListFilter::Groups
        && !matches!(row.context.kind, ContextKind::Group | ContextKind::MlsGroup)
    {
        return None;
    }
    let mls_summary = (row.context.kind == ContextKind::MlsGroup)
        .then(|| {
            ramflux_desktop_core::mls_group::group_of(&row.context.id)
                .and_then(|g| store.mls_group(g))
        })
        .flatten();
    let preview = if mls_summary.is_some_and(|g| g.dissolved) {
        tr("group.state.dissolved")
    } else {
        match row.preview {
            Preview::Text(text) if ramflux_desktop_core::mls_group::contains_invite_link(text) => {
                tr("group.invite.dm_card_title")
            }
            Preview::Text(text) => ramflux_desktop_navigation::row::list_text(text),
            Preview::VoiceNote { duration_ms } => match duration_ms.filter(|&ms| ms > 0) {
                Some(ms) => crate::i18n::tr_args(
                    "moment.voice_note.with_duration",
                    &[("duration", &ramflux_desktop_core::format_voice_duration(ms))],
                ),
                None => tr("moment.voice_note.label"),
            },
            Preview::Deleted => tr(if row.receipt.is_some() {
                "moment.message.deleted_own"
            } else {
                "moment.message.deleted"
            }),
            Preview::Unavailable => tr("navigation.not_loaded"),
            Preview::Attachment => tr("moment.message.attachment"),
            // No placeholder subtitle (D-8): a row whose latest message is
            // not known shows its title and time only.
            Preview::Activity => SharedString::default(),
            Preview::Empty => tr("navigation.empty_preview"),
        }
    };
    let is_notepad = row.context.is_notepad();
    let agent = row.context.kind == ContextKind::Direct
        && row.context.participants.iter().any(|id| {
            store.participant(id).is_some_and(|p| p.kind == ParticipantKind::Agent || p.ai_flag)
        });
    let mls_mentions = mls_summary.map_or(0, |g| g.unread_mentions);
    let title = if is_notepad {
        tr("notepad.title")
    } else if matches!(row.context.kind, ContextKind::Group | ContextKind::MlsGroup)
        && row.title.trim().is_empty()
    {
        tr("group.unnamed")
    } else {
        ramflux_desktop_navigation::row::list_text(&row.title)
    };
    let preview = if is_notepad && matches!(row.preview, Preview::Empty) {
        tr("notepad.subtitle")
    } else {
        preview
    };
    Some(Entry {
        id: row.context.id.clone(),
        at: row.at,
        title,
        preview,
        time: row
            .at
            .filter(|at| at.0 > 0)
            .map_or_else(SharedString::default, |at| i18n::time_of_day(at).into()),
        kind: if is_notepad {
            AvatarKind::Notepad
        } else if agent {
            AvatarKind::Agent
        } else if matches!(row.context.kind, ContextKind::Group | ContextKind::MlsGroup) {
            AvatarKind::Group
        } else {
            AvatarKind::Person
        },
        is_notepad,
        pinned: row.context.pinned,
        pin_order: row.context.pin_order,
        muted: row.context.muted,
        archived: row.context.archived,
        needs_me: if is_notepad {
            0
        } else {
            row.attention.max(usize::try_from(mls_mentions).unwrap_or(usize::MAX))
        },
        unread: if is_notepad { 0 } else { row.context.unread },
        identity_changed: row.context.kind == ContextKind::Direct && {
            let me = ramflux_desktop_core::selectors::self_participant(store);
            row.context.participants.iter().any(|id| {
                Some(id) != me.as_ref()
                    && store.participant(id).is_some_and(|p| p.identity.is_changed())
            })
        },
        avatar_path: match row.context.kind {
            ContextKind::Direct => {
                let me = ramflux_desktop_core::selectors::self_participant(store);
                row.context
                    .participants
                    .iter()
                    .find(|id| Some(*id) != me.as_ref())
                    .and_then(|peer| store.contact_avatar_path(peer))
                    .map(str::to_owned)
            }
            ContextKind::MlsGroup => ramflux_desktop_core::mls_group::group_of(&row.context.id)
                .and_then(|g| store.mls_avatar_path(g))
                .map(str::to_owned),
            _ => None,
        },
    })
}

fn accessible_name(entry: &Entry) -> SharedString {
    let mut text = vec![entry.title.to_string()];
    if !entry.preview.is_empty() {
        text.push(entry.preview.to_string());
    }
    // The AI marker is the avatar's shape and color; said in words too.
    if entry.kind == AvatarKind::Agent {
        text.push(tr("message_ui.agent").to_string());
    }
    if entry.pinned {
        text.push(tr("stack.pinned").to_string());
    }
    if entry.muted {
        text.push(tr("stack.muted").to_string());
    }
    if entry.unread > 0 {
        text.push(tr_args("stack.unread", &[("count", &entry.unread.to_string())]).to_string());
    }
    if entry.identity_changed {
        text.push(tr("identity.state.changed").to_string());
    }
    if entry.needs_me > 0 {
        text.push(tr_args("stack.needs_me", &[("count", &entry.needs_me.to_string())]).to_string());
    }
    crate::i18n::clauses(&text)
}

impl Render for ContextStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx).store();
        let (request_count, _) = strangers(store);
        let archived_count = count_archived_for_filter(store, self.filter);
        let showing_archived = self.showing_archived;
        let placeholder = if self.rows.is_empty() && !self.query_invalid {
            crate::list_state::placeholder(
                if showing_archived { "archived-empty-state" } else { "stack-list-state" },
                crate::list_state::of(store, Listing::Contexts, true),
                if !self.query.read(cx).value().is_empty() {
                    "navigation.no_matches"
                } else if showing_archived {
                    "stack.archived_empty"
                } else {
                    "stack.empty"
                },
                cx,
            )
        } else {
            None
        };
        let store_handle = self.store.clone();
        let this = cx.weak_entity();
        let new_menu = Button::new("stack-new")
            .ghost()
            .small()
            .size(ramflux_desktop_navigation::scale::design_px(28.0))
            .icon(IconName::Plus)
            .accessibility_label(tr("stack.new"))
            .tooltip(tr("stack.new"))
            .dropdown_menu(move |menu, _, cx| {
                // Collect contacts lazily when the '+' menu actually opens
                // instead of cloning every contact on every frame.
                let store = store_handle.read(cx).store();
                let contacts: Vec<(ParticipantId, String)> = selectors::contacts(store)
                    .into_iter()
                    .filter(|p| p.link_state() == ContactLink::Accepted)
                    .map(|p| (p.id.clone(), p.display.clone()))
                    .collect();
                let emit = |event: ContextStackEvent| {
                    let this = this.clone();
                    move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                        this.update(cx, |_, cx| cx.emit(event.clone())).ok();
                    }
                };
                let menu = menu
                    .min_w(gpui_kit::px(210.0))
                    .item(
                        PopupMenuItem::new(tr("notepad.title"))
                            .icon(IconName::FileText)
                            .on_click(emit(ContextStackEvent::OpenNotepad)),
                    )
                    .separator();
                let menu = contacts.iter().fold(menu, |menu, (id, name)| {
                    menu.item(
                        PopupMenuItem::new(tr_args("stack.new_with", &[("name", name)]))
                            .on_click(emit(ContextStackEvent::NewConversation(id.clone()))),
                    )
                });
                let menu = if contacts.is_empty() {
                    menu.item(PopupMenuItem::new(tr("stack.new_no_contacts")).disabled(true))
                } else {
                    menu
                };
                menu.separator()
                    .item(
                        PopupMenuItem::new(tr("stack.new_group"))
                            .on_click(emit(ContextStackEvent::NewGroup)),
                    )
                    .item(
                        PopupMenuItem::new(tr("stack.add_contact"))
                            .on_click(emit(ContextStackEvent::AddContact)),
                    )
            });
        let palette = ramflux_desktop_navigation::palette(cx);
        // Design board 02: 64 px rows 16 px apart.
        let row_height = window.rem_size() * theme::ROW_REM + window.rem_size() * (16.0 / 15.0);
        if self.row_height != row_height {
            self.row_height = row_height;
            self.sizes = Rc::new(vec![size(px(0.), row_height); self.rows.len()]);
        }
        let sizes = self.sizes.clone();
        let list =
            v_virtual_list(cx.entity(), "conversation-rows", sizes, |this, range, window, cx| {
                range
                    .filter_map(|ix| {
                        let entry = this.rows.get(ix)?;
                        let id = entry.id.clone();
                        let selected = this.current.as_ref() == Some(&id);
                        let mut content = Row::new(entry.title.clone(), entry.preview.clone());
                        content.time = entry.time.clone();
                        content.unread = entry.unread;
                        content.attention = entry.needs_me;
                        content.warning = entry.identity_changed;
                        content.kind = entry.kind;
                        content.pinned = entry.pinned;
                        content.avatar_path.clone_from(&entry.avatar_path);
                        content.selected = selected;
                        // The AI marker after an agent's name (D-8).
                        content.marker =
                            (entry.kind == AvatarKind::Agent).then(|| tr("stack.ai_marker"));
                        let keyboard_active = ix == this.active
                            && this.query.read(cx).focus_handle(cx).is_focused(window);
                        let border = if keyboard_active {
                            cx.theme().ring
                        } else {
                            crate::style::list_row_border(selected, cx)
                        };
                        let entry_pinned = entry.pinned;
                        let entry_archived = entry.archived;
                        let entry_notepad = entry.is_notepad;
                        let menu_id = id.clone();
                        let weak_stack = cx.weak_entity();
                        Some(
                            div()
                                .id(domain_id("stack-row", &id))
                                .test_support()
                                .pb(gpui_kit::rems(16.0 / 15.0))
                                .context_menu(move |menu, _, _| {
                                    let pin_id = menu_id.clone();
                                    let pin_weak = weak_stack.clone();
                                    let archive_id = menu_id.clone();
                                    let archive_weak = weak_stack.clone();
                                    let hide_id = menu_id.clone();
                                    let hide_weak = weak_stack.clone();
                                    let purge_id = menu_id.clone();
                                    let purge_weak = weak_stack.clone();
                                    let pin_label = tr(if entry_pinned {
                                        "conversation.unpin"
                                    } else {
                                        "conversation.pin"
                                    });
                                    let mut menu = menu.item(
                                        PopupMenuItem::new(pin_label)
                                            .icon(if entry_pinned {
                                                IconName::StarOff
                                            } else {
                                                IconName::Star
                                            })
                                            .on_click(move |_, _, cx| {
                                                pin_weak
                                                    .update(cx, |_, cx| {
                                                        cx.emit(ContextStackEvent::Pin {
                                                            context_id: pin_id.clone(),
                                                            pinned: !entry_pinned,
                                                        });
                                                    })
                                                    .ok();
                                            }),
                                    );
                                    if !entry_notepad {
                                        let archive_label = tr(if entry_archived {
                                            "stack.action.unarchive"
                                        } else {
                                            "stack.action.archive"
                                        });
                                        let archive_icon = if entry_archived {
                                            IconName::ArchiveRestore
                                        } else {
                                            IconName::Archive
                                        };
                                        menu = menu.item(
                                            PopupMenuItem::new(archive_label)
                                                .icon(archive_icon)
                                                .on_click(move |_, _, cx| {
                                                    archive_weak
                                                        .update(cx, |_, cx| {
                                                            cx.emit(ContextStackEvent::Archive {
                                                                context_id: archive_id.clone(),
                                                                archived: !entry_archived,
                                                            });
                                                        })
                                                        .ok();
                                                }),
                                        );
                                    }
                                    menu.item(
                                        PopupMenuItem::new(tr("stack.action.hide"))
                                            .icon(IconName::EyeOff)
                                            .on_click(move |_, _, cx| {
                                                hide_weak
                                                    .update(cx, |_, cx| {
                                                        cx.emit(ContextStackEvent::Hide {
                                                            context_id: hide_id.clone(),
                                                        });
                                                    })
                                                    .ok();
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(tr(if entry_notepad {
                                            "notepad.clear_action"
                                        } else {
                                            "stack.action.delete"
                                        }))
                                        .icon(IconName::Trash)
                                        .on_click(
                                            move |_, _, cx| {
                                                purge_weak
                                                    .update(cx, |_, cx| {
                                                        cx.emit(ContextStackEvent::Purge {
                                                            context_id: purge_id.clone(),
                                                        });
                                                    })
                                                    .ok();
                                            },
                                        ),
                                    )
                                })
                                .child(
                                    Button::new(domain_id("stack", &id))
                                        .custom(crate::style::list_row_variant(selected, cx))
                                        .w_full()
                                        .h(gpui_kit::rems(theme::ROW_REM))
                                        .px(space(3.))
                                        // Design `List row / Conversation`: md radius.
                                        .rounded(gpui_kit::px(
                                            ramflux_desktop_navigation::palette(cx).radius_md,
                                        ))
                                        .border_1()
                                        .border_color(border)
                                        .selected(selected)
                                        .accessibility_label(accessible_name(entry))
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(ContextStackEvent::Selected(id.clone()))
                                        }))
                                        .child(content.content(cx)),
                                )
                                .into_any_element(),
                        )
                    })
                    .collect()
            })
            .track_scroll(&self.scroll);
        v_flex()
            .id("context-stack")
            .key_context("ConversationList")
            .h_full()
            .w_full()
            .min_w_0()
            .min_h_0()
            .on_action(cx.listener(|this, _: &NextConversation, window, cx| {
                this.move_cursor(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousConversation, window, cx| {
                this.move_cursor(false, window, cx)
            }))
            .bg(palette.nav)
            .border_end_1()
            .border_color(palette.line)
            .px(space(3.))
            .pt(gpui_kit::rems(24.0 / 15.0))
            .gap(space(4.))
            // Design board 02: the list title with its add command, the
            // search field, then the strangers entry as the first row.
            .child(
                h_flex()
                    .px(space(2.))
                    .h(gpui_kit::rems(28.0 / 15.0))
                    .items_center()
                    .gap(space(1.))
                    .when(showing_archived, |bar| {
                        bar.child(
                            Button::new("archived-back")
                                .ghost()
                                .small()
                                .icon(back_icon())
                                .accessibility_label(tr("navigation.back"))
                                .tooltip(tr("navigation.back"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_showing_archived(false, cx);
                                })),
                        )
                    })
                    .child({
                        let header_title = tr(if showing_archived {
                            "stack.archived"
                        } else {
                            match self.filter {
                                ListFilter::Messages => "navigation.messages",
                                ListFilter::Groups => "navigation.groups",
                            }
                        });
                        div()
                            .id("stack-header-title")
                            .test_support()
                            .role(gpui_kit::Role::Heading)
                            .aria_label(header_title.clone())
                            .flex_1()
                            .text_size(gpui_kit::rems(palette.size_title / 15.0))
                            .font_semibold()
                            .child(header_title)
                    })
                    .when(!showing_archived, |bar| {
                        bar.child(
                            Button::new("stack-archived-toggle")
                                .ghost()
                                .small()
                                .icon(IconName::Archive)
                                .accessibility_label(tr("stack.archived"))
                                .tooltip(tr("stack.archived"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_showing_archived(true, cx);
                                })),
                        )
                        .child(new_menu)
                    }),
            )
            // Design `RF / Search field` with its shortcut: the visible way
            // into the command palette.
            .child(super::sections::directory::search_input(
                "conversation-search",
                &self.query,
                tr("navigation.search"),
                Some(
                    Button::new("open-palette")
                        .ghost()
                        .xsmall()
                        .label(tr(if cfg!(target_os = "macos") {
                            "palette.shortcut_mac"
                        } else {
                            "palette.shortcut_other"
                        }))
                        .accessibility_label(tr("status.palette"))
                        .tooltip(tr("status.palette"))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::OpenPalette), cx)
                        })
                        .into_any_element(),
                ),
                cx,
            ))
            // The strangers entry belongs to the primary message list only (boards 02, E01).
            // Shown only while someone waits for an answer.
            .when(
                !showing_archived && self.filter == ListFilter::Messages && request_count > 0,
                |pane| {
                    pane.child({
                        let mut row = Row::new(
                            tr("navigation.strangers"),
                            tr_args(
                                "navigation.strangers_detail",
                                &[("count", &request_count.to_string())],
                            ),
                        );
                        row.glyph = Some("?".into());
                        row.unread = u32::try_from(request_count).unwrap_or(u32::MAX);
                        Button::new("strangers-entry")
                            .custom(crate::style::list_row_variant(false, cx))
                            .w_full()
                            .h(gpui_kit::rems(theme::ROW_REM))
                            .px(space(3.))
                            .rounded(gpui_kit::px(palette.radius_md))
                            .border_1()
                            .border_color(crate::style::list_row_border(false, cx))
                            .accessibility_label(tr_args(
                                "navigation.strangers_count",
                                &[("count", &request_count.to_string())],
                            ))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(ContextStackEvent::Strangers)),
                            )
                            .child(row.content(cx))
                    })
                },
            )
            // Compact Archived folder entry row when the user has archived threads.
            .when(!showing_archived && archived_count > 0, |pane| {
                let count_label = SharedString::from(archived_count.to_string());
                let archived_title = tr("stack.archived");
                let spoken = i18n::join(&archived_title, &count_label);
                pane.child(
                    Button::new("archived-entry")
                        .custom(crate::style::list_row_variant(false, cx))
                        .w_full()
                        .h(gpui_kit::rems(42.0 / 15.0))
                        .px(space(3.))
                        .rounded(gpui_kit::px(palette.radius_md))
                        .border_1()
                        .border_color(crate::style::list_row_border(false, cx))
                        .accessibility_label(spoken)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_showing_archived(true, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap(space(2.5))
                                .child(
                                    Icon::new(IconName::Archive)
                                        .small()
                                        .text_color(palette.secondary),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(text_secondary())
                                        .font_medium()
                                        .text_color(palette.text)
                                        .child(archived_title),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(gpui_kit::rems(palette.size_caption / 15.0))
                                        .text_color(palette.secondary)
                                        .child(count_label),
                                )
                                .child(
                                    Icon::new(forward_icon())
                                        .xsmall()
                                        .text_color(palette.secondary),
                                ),
                        ),
                )
            })
            .children(placeholder)
            .when(self.query_invalid, |pane| {
                pane.child(
                    div()
                        .id("conversation-query-error")
                        .test_support()
                        .role(gpui_kit::Role::Status)
                        .aria_label(tr("navigation.query_error"))
                        .px(space(3.))
                        .pb(space(2.))
                        .text_size(text_secondary())
                        .text_color(cx.theme().danger)
                        .child(tr("navigation.query_error")),
                )
            })
            .child(div().flex_1().min_h_0().child(list))
    }
}
