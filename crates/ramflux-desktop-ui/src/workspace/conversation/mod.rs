// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The conversation field: the current context's timeline, the confirmation
//! strip and the composer. It is the center panel of the workspace dock.
//!
//! Rows are grouped by local day (today, yesterday, date headers). The field
//! owns view-local state only ([`view_state::ViewState`]): expanded rows,
//! surface form fields, conflict compare views, the highlighted row. The
//! moment level consumes expand and field edits (rule B1) and adds collected
//! form values to surface actions before they bubble on (rule B3).

pub(crate) mod header;
mod rows;
mod selection;
mod view_state;

use std::rc::Rc;

use crate::style::{ButtonKind, DesignButton as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    Role, Subscription, TestSupportExt as _, WeakEntity, Window, div,
};
use ramflux_desktop_core::{
    AgentApproval, ContextId, ContextKind, Listing, MomentId, Scope, Store, UiEvent, UiEventKind,
    selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{
    DesignText as _, design_px, space, style, text_caption, text_secondary,
};

use crate::app::{ChangeSet, StoreEvent, StoreHandle, wall_clock_now};
use crate::bubble::EventSink;
use crate::i18n::{tr, tr_args};
use crate::ids::domain_id;
use crate::moments::MomentView;
use crate::root::{ConfirmHost, IntentRoot};

use super::composer::Composer;
use super::new_conversation::NewConversation;
use rows::{RowUpdate, Rows};
use view_state::ViewState;

pub use header::{TIMERS, timer_label};

/// The conversation field view.
pub struct Conversation {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    root_sink: EventSink,
    context_id: Option<ContextId>,
    rows: Rows,
    scroller: Entity<MessageScrollerState>,
    view: ViewState,
    highlighted: Option<MomentId>,
    composer: Entity<Composer>,
    draft: Option<Entity<NewConversation>>,
    focus_handle: FocusHandle,
    highlight_focus: FocusHandle,
    /// The dock tool open beside the conversation, if any.
    open_tool: Option<crate::workspace::DockTool>,
    /// The window's status banner, shown under the header (design B38)
    /// while this view is the workspace's detail.
    status: Option<gpui_kit::AnyView>,
    /// The oldest row shown when older history was last asked for: asked
    /// again only once older rows arrived (and were scrolled to).
    older_asked: Option<MomentId>,
    /// The wait until a transient MLS group send cooldown ends: it only
    /// redraws, never sends. Dropping it cancels it.
    rate_timer: Option<(ramflux_desktop_core::Timestamp, gpui_kit::Task<()>)>,
    /// The wake for the end of group commit pacing (an MLS group shown): it
    /// only redraws, so the admin entries come back; nothing is called.
    paced_timer: Option<(ramflux_desktop_core::Timestamp, gpui_kit::Task<()>)>,
    /// A row to bring into view that may sit on an older page (the
    /// placeholder of the messages this device could not read): the
    /// workspace asks for the older pages, then the row is scrolled to.
    seek: Option<Seek>,
    /// Inbound trusted sticker objects already auto-pulled this session (prevents retry loops).
    auto_pulled_stickers: std::collections::BTreeSet<ramflux_desktop_core::ObjectId>,
    /// Inbound video clicked while undownloaded: `(object_id, seen_under_way)`
    /// so it auto-opens as soon as download completes while on this chat.
    pending_open_video: Option<(ramflux_desktop_core::ObjectId, bool)>,
    _subscriptions: Vec<Subscription>,
}

/// A row being brought into view.
#[derive(Debug, Clone)]
struct Seek {
    moment: MomentId,
    /// The older pages are in: the row is scrolled to once it is a row.
    ready: bool,
    /// The pages are in and the row is not there.
    missing: bool,
}

impl EventEmitter<PanelEvent> for Conversation {}

impl Focusable for Conversation {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for Conversation {
    fn panel_name(&self) -> &'static str {
        // Must match the name the workspace persists layouts under.
        "Conversation"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for Conversation {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        tr("conversation.title")
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}

impl Conversation {
    /// Notes the dock tool open beside the conversation: the header shows
    /// the tool switcher only while none is (the open panel carries it).
    pub fn set_open_tool(&mut self, tool: Option<crate::workspace::DockTool>) {
        self.open_tool = tool;
    }

    /// Hands the window's status banner to this view (or takes it back).
    pub fn set_status(&mut self, status: Option<gpui_kit::AnyView>) {
        self.status = status;
    }

    /// A field with no context, emitting through the root sink.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        composer: Entity<Composer>,
        cx: &mut Context<Self>,
    ) -> Self {
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let voice_playback = crate::voice_playback::playback_entity(cx);
        let reaction_overlay = crate::moments::reaction_bar::overlay_entity(cx);
        let subscriptions = vec![
            cx.observe(&scroller, |_, _, cx| cx.notify()),
            cx.observe(&voice_playback, |_, _, cx| cx.notify()),
            cx.observe(&reaction_overlay, |_, _, cx| cx.notify()),
            cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
                let StoreEvent::Changed(changes) = event else { return };
                let playback = crate::voice_playback::playback_entity(cx);
                if changes.is_reset()
                    || !ramflux_desktop_core::projection::conversations::is_visible(
                        store.read(cx).store(),
                    )
                {
                    this.pending_open_video = None;
                    playback.update(cx, |p, cx| p.stop_all(cx));
                } else {
                    let store_ref = store.read(cx).store().clone();
                    playback.update(cx, |p, cx| p.reconcile_store(&store_ref, Some(changes), cx));
                }
                let Some(context_id) = this.context_id.clone() else {
                    // The placeholder tells loading from no conversations.
                    if changes.touches_listings() {
                        cx.notify();
                    }
                    return;
                };
                if let Some((ref id, ref mut seen_under_way)) = this.pending_open_video
                    && let Some(obj) = store.read(cx).store().object(id)
                {
                    if obj.transfer.is_under_way() {
                        *seen_under_way = true;
                    } else if obj.openable() {
                        cx.notify();
                    } else if obj.transfer.is_final()
                        || (*seen_under_way
                            && matches!(
                                obj.transfer,
                                ramflux_desktop_core::TransferState::Failed { .. }
                                    | ramflux_desktop_core::TransferState::Complete
                            ))
                    {
                        this.pending_open_video = None;
                    }
                }
                if changes.touches_context(store.read(cx).store(), &context_id) {
                    this.sync_rows(Some(changes), cx);
                }
                if changes.domain().agents {
                    cx.notify();
                }
            }),
            cx.observe(&root, |_, _, cx| cx.notify()),
            // Rows keep translated text (day headers): build them again.
            crate::i18n::on_locale_switch(cx, |this, cx| this.retranslate_rows(cx)),
        ];
        Self {
            root_sink: IntentRoot::sink(&root),
            store,
            root,
            context_id: None,
            rows: Rows::default(),
            scroller,
            older_asked: None,
            rate_timer: None,
            paced_timer: None,
            seek: None,
            view: ViewState::default(),
            highlighted: None,
            composer,
            draft: None,
            focus_handle: cx.focus_handle(),
            highlight_focus: cx.focus_handle().tab_stop(true),
            open_tool: None,
            status: None,
            auto_pulled_stickers: std::collections::BTreeSet::new(),
            pending_open_video: None,
            _subscriptions: subscriptions,
        }
    }

    /// Shows a new-conversation draft in place of a context, or stops.
    pub fn set_draft(&mut self, draft: Option<Entity<NewConversation>>, cx: &mut Context<Self>) {
        if self.draft.as_ref().map(Entity::entity_id) != draft.as_ref().map(Entity::entity_id) {
            self.draft = draft;
            cx.notify();
        }
    }

    /// The shown context.
    pub fn context_id(&self) -> Option<&ContextId> {
        self.context_id.as_ref()
    }

    /// Ids of the shown rows in timeline order.
    pub fn row_ids(&self) -> Vec<MomentId> {
        self.rows.as_slice().iter().map(|row| row.moment.id.clone()).collect()
    }

    /// Number of shown rows.
    pub fn row_count(&self) -> usize {
        self.rows.as_slice().len()
    }

    /// Whether the shown row of `id` has its message text (false while the
    /// body is being loaded again).
    pub fn has_body(&self, id: &MomentId) -> bool {
        self.rows
            .position(id)
            .and_then(|ix| self.rows.as_slice().get(ix))
            .is_some_and(|row| row.body.is_some())
    }

    /// Native text-selection state, absent after eviction, deletion or lock.
    pub fn message_text_state(
        &self,
        id: &MomentId,
    ) -> Option<&Entity<gpui_kit::component::input::TextareaState>> {
        self.view.message_text(id)
    }

    /// Retained message-selection entries, created entities, and rows examined
    /// by the latest source delta; counters expose the virtualization contract.
    pub fn message_selection_counts(&self) -> (usize, usize, usize) {
        let sel = self.view.selection();
        (sel.len(), sel.created, sel.last_touched)
    }

    /// Auto-pulls a trusted inbound sticker (<= 512 KiB) at most once so it
    /// upgrades seamlessly from its inline WebP thumbnail to full resolution.
    fn auto_pull_sticker(
        &mut self,
        moment_id: MomentId,
        object_id: ramflux_desktop_core::ObjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.auto_pulled_stickers.insert(object_id.clone()) {
            return;
        }
        let Some(context_id) = self.context_id.clone() else {
            return;
        };
        let sink = self
            .root_sink
            .scoped(Scope::Context(context_id))
            .scoped(Scope::Moment(moment_id))
            .scoped(Scope::Block(ramflux_desktop_core::BlockId::new("object-actions")));
        sink.emit(
            UiEventKind::ObjectActionPressed {
                object_id,
                action: ramflux_desktop_core::ObjectAction::Pull,
            },
            window,
            cx,
        );
    }

    /// The wait for a transient send cooldown ended: the composer and Retry
    /// come back (nothing is sent).
    fn rate_lock_elapsed(&mut self, cx: &mut Context<Self>) {
        self.rate_timer = None;
        if let Some(id) = self.context_id.clone() {
            let _ = self.rows.sync(self.store.read(cx), &id, None);
        }
        cx.notify();
    }

    /// Keeps one timer for the lock of the shown group: armed for its reset
    /// time, dropped when there is no lock (an account lock clears it).
    fn follow_rate_lock(
        &mut self,
        until: Option<ramflux_desktop_core::Timestamp>,
        now: ramflux_desktop_core::Timestamp,
        cx: &mut Context<Self>,
    ) {
        match until {
            None => self.rate_timer = None,
            Some(until) if self.rate_timer.as_ref().map(|(at, _)| *at) != Some(until) => {
                let wait = std::time::Duration::from_millis(until.saturating_since(now) + 50);
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update(cx, |field, cx| field.rate_lock_elapsed(cx)).ok();
                });
                self.rate_timer = Some((until, task));
            }
            Some(_) => {}
        }
    }

    /// Arms one wake for the end of group commit pacing (`until`), or drops
    /// it. The wake redraws every view; it calls nothing.
    fn follow_paced(
        &mut self,
        until: Option<ramflux_desktop_core::Timestamp>,
        now: ramflux_desktop_core::Timestamp,
        cx: &mut Context<Self>,
    ) {
        match until {
            None => self.paced_timer = None,
            Some(until) if self.paced_timer.as_ref().map(|(at, _)| *at) != Some(until) => {
                let wait = std::time::Duration::from_millis(until.saturating_since(now) + 50);
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update(cx, |field, cx| {
                        field.paced_timer = None;
                        cx.refresh_windows();
                        cx.notify();
                    })
                    .ok();
                });
                self.paced_timer = Some((until, task));
            }
            Some(_) => {}
        }
    }

    /// The oldest row shown came into view: the source is asked for the
    /// history before it, once per oldest row.
    fn reached_top(&mut self, top: &MomentId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(context) = self.context_id.clone() else { return };
        if self.older_asked.as_ref() == Some(top) {
            return;
        }
        // An MLS group asks for the history before its oldest post through
        // the intent (once per oldest row, and only while older rows exist).
        if let Some(group) = ramflux_desktop_core::mls_group::group_of(&context) {
            let oldest = self.store.read(cx).store().mls_timeline(group).and_then(|tl| {
                (tl.more_older && !tl.older_in_flight)
                    .then(|| tl.posted.keys().next().copied())
                    .flatten()
            });
            if let Some(oldest) = oldest {
                self.older_asked = Some(top.clone());
                self.root_sink.scoped(Scope::Context(context.clone())).emit(
                    UiEventKind::MlsHistoryRequested {
                        group_id: group.to_owned(),
                        direction: ramflux_desktop_core::mls_group::HistoryDirection::Before(
                            oldest,
                        ),
                    },
                    window,
                    cx,
                );
            }
            return;
        }
        self.older_asked = Some(top.clone());
        self.store.update(cx, |store, _| store.request_older(&context));
    }

    fn ensure_visible_message(
        &mut self,
        id: &MomentId,
        visible: &std::collections::BTreeSet<MomentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let created = self
            .rows
            .position(id)
            .and_then(|ix| self.rows.as_slice().get(ix))
            .is_some_and(|row| self.view.selection_mut().ensure(row, visible, window, cx));
        if created {
            if let Some(input) = self.view.selection().text(id).cloned() {
                let id = id.clone();
                let observed_id = id.clone();
                let subscription =
                    cx.observe(&input, move |this, _, cx| this.remeasure(&observed_id, cx));
                self.view.selection_mut().observe(&id, subscription);
            }
            self.remeasure(id, cx);
        }
    }

    /// The scroller state (virtual list bookkeeping), for tests.
    pub fn scroller(&self) -> &Entity<MessageScrollerState> {
        &self.scroller
    }

    /// Day headers in row order (`None` for rows that continue a day).
    pub fn day_headers(&self) -> Vec<Option<String>> {
        self.rows
            .as_slice()
            .iter()
            .map(|row| row.day_header.as_ref().map(ToString::to_string))
            .collect()
    }

    /// Whether a row's disclosure is expanded.
    pub fn is_expanded(&self, id: &MomentId) -> bool {
        self.view.is_expanded(id)
    }

    /// The highlighted row.
    pub fn highlighted(&self) -> Option<&MomentId> {
        self.highlighted.as_ref()
    }

    /// Shows another context. View-local state of the previous one is dropped.
    pub fn set_context(&mut self, context_id: Option<ContextId>, cx: &mut Context<Self>) {
        if self.context_id == context_id {
            return;
        }
        crate::moments::reaction_bar::close_quick_and_clear_anchors(cx);
        self.context_id = context_id;
        self.view = ViewState::default();
        self.highlighted = None;
        self.seek = None;
        self.pending_open_video = None;
        self.rows.clear();
        self.sync_rows(None, cx);
    }

    /// Highlights a moment and scrolls it into view.
    pub fn focus_moment(&mut self, id: &MomentId, cx: &mut Context<Self>) {
        let Some(ix) = self.rows.position(id) else { return };
        self.highlighted = Some(id.clone());
        self.scroller.update(cx, |state, cx| {
            let _ = state.scroll_to_item(ix, cx);
        });
        cx.notify();
    }

    /// Starts bringing `id` into view: the older pages it may sit on are
    /// asked for by the workspace, which calls [`Self::seek_ready`] once
    /// they are in. Until then the banner reads that the row is being found.
    pub fn seek(&mut self, id: MomentId, cx: &mut Context<Self>) {
        self.seek = Some(Seek { moment: id, ready: false, missing: false });
        cx.notify();
    }

    /// The row being brought into view while its pages are asked for.
    pub fn seeking(&self) -> Option<&MomentId> {
        self.seek.as_ref().filter(|s| !s.ready && !s.missing).map(|s| &s.moment)
    }

    /// How the seek stands for the banner: being found, or not found.
    pub fn seek_state(&self) -> Option<crate::workspace::mls_group::banners::Seek> {
        use crate::workspace::mls_group::banners::Seek as State;
        self.seek.as_ref().map(|s| if s.missing { State::Missing } else { State::Finding })
    }

    /// The older pages are in: the row is scrolled to and highlighted, or,
    /// when it is not in the timeline, the seek ends as not found.
    pub fn seek_ready(&mut self, cx: &mut Context<Self>) {
        let Some(seek) = self.seek.as_mut().filter(|s| !s.ready && !s.missing) else { return };
        seek.ready = true;
        let moment = seek.moment.clone();
        if self.rows.position(&moment).is_some() {
            self.seek = None;
            self.focus_moment(&moment, cx);
            return;
        }
        // A row the store has and these rows do not yet: the next sync
        // scrolls to it.
        let pending = self.context_id.as_ref().is_some_and(|context| {
            self.store.read(cx).store().moment(&moment).is_some_and(|m| &m.context_id == context)
        });
        if !pending && let Some(seek) = self.seek.as_mut() {
            seek.missing = true;
        }
        cx.notify();
    }

    /// Ends a seek with no scrolling.
    pub fn cancel_seek(&mut self, cx: &mut Context<Self>) {
        if self.seek.take().is_some() {
            cx.notify();
        }
    }

    /// Moves keyboard focus to the highlighted row, so Tab reaches its
    /// controls (approve, deny, details) next.
    pub fn focus_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.highlighted.is_some() {
            window.focus(&self.highlight_focus, cx);
            cx.notify();
        }
    }

    /// The keyboard focus of the highlighted row.
    pub fn highlight_focus(&self) -> &FocusHandle {
        &self.highlight_focus
    }

    fn remeasure(&mut self, id: &MomentId, cx: &mut Context<Self>) {
        if let Some(ix) = self.rows.position(id) {
            self.scroller.update(cx, |state, cx| {
                let _ = state.remeasure_items(ix..ix + 1, cx);
            });
        }
        cx.notify();
    }

    /// Toggles a row's disclosure. Called from the moment-level sink.
    pub fn set_expanded(&mut self, id: &MomentId, expanded: bool, cx: &mut Context<Self>) {
        if self.view.set_expanded(id, expanded) {
            self.remeasure(id, cx);
        }
    }

    /// The pin command for the shown context.
    pub fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(context_id) = self.context_id.clone() else { return };
        let pinned = self.store.read(cx).store().context(&context_id).is_some_and(|c| c.pinned);
        self.root_sink.scoped(Scope::Context(context_id)).emit(
            UiEventKind::PinToggled { pinned: !pinned },
            window,
            cx,
        );
    }

    /// Brings the rows up to date (patched for `changes` when possible)
    /// and tells the virtual list exactly what moved.
    fn sync_rows(&mut self, changes: Option<&ChangeSet>, cx: &mut Context<Self>) {
        let before: Vec<MomentId> =
            self.rows.as_slice().iter().map(|row| row.moment.id.clone()).collect();
        let update = match &self.context_id {
            Some(id) => self.rows.sync(self.store.read(cx), id, changes),
            None => self.rows.clear(),
        };
        // A rebuild that kept every row in order only re-measures, and one
        // that put older rows before them (a page of older history) prepends
        // them: the reader stays where they were.
        let kept = matches!(update, RowUpdate::Reset)
            .then(|| {
                let after = self.rows.as_slice();
                let added = after.len().checked_sub(before.len())?;
                (!before.is_empty()
                    && after[added..].iter().map(|row| &row.moment.id).eq(before.iter()))
                .then_some(added)
            })
            .flatten();
        self.view.selection_mut().last_touched = 0;
        match &update {
            RowUpdate::Reset => self.view.selection_mut().clear(),
            RowUpdate::Patched { changed, appended } => {
                for ix in changed.iter().copied().chain(
                    self.rows.as_slice().len().saturating_sub(*appended)
                        ..self.rows.as_slice().len(),
                ) {
                    if let Some(row) = self.rows.as_slice().get(ix) {
                        self.view.selection_mut().changed(row);
                    }
                }
            }
            RowUpdate::None => {}
        }
        let count = self.rows.as_slice().len();
        self.scroller.update(cx, |state, cx| match update {
            RowUpdate::None => {}
            RowUpdate::Reset if kept == Some(0) => state.remeasure(cx),
            RowUpdate::Reset if let Some(added) = kept => {
                let _ = state.prepend(added, cx);
                state.remeasure(cx);
            }
            RowUpdate::Reset => state.reset(count, cx),
            RowUpdate::Patched { changed, appended } => {
                for ix in changed {
                    let end = (ix + 2).min(count);
                    let _ = state.remeasure_items(ix..end, cx);
                }
                if appended > 0 {
                    let _ = state.append(appended, cx);
                }
            }
        });
        // A seek whose pages are in scrolls once its row is a row.
        if let Some(moment) = self
            .seek
            .as_ref()
            .filter(|s| s.ready && !s.missing)
            .map(|s| s.moment.clone())
            .filter(|m| self.rows.position(m).is_some())
        {
            self.seek = None;
            self.focus_moment(&moment, cx);
        }
        cx.notify();
    }

    /// Builds every row again in the new locale, keeping the scroll
    /// position; rows whose text changed length are measured again.
    fn retranslate_rows(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.context_id.clone() else { return };
        let _ = self.rows.sync(self.store.read(cx), &id, None);
        let count = self.rows.as_slice().len();
        self.scroller.update(cx, |state, cx| {
            if state.item_count() == count {
                state.remeasure(cx);
            } else {
                state.reset(count, cx);
            }
        });
        cx.notify();
    }

    /// The moment-level sink: consumes expand and field edits (B1) and adds
    /// the surface's form values to action invocations (B3).
    fn moment_sink(this: WeakEntity<Self>, context_sink: &EventSink, id: &MomentId) -> EventSink {
        let moment_id = id.clone();
        context_sink.scoped_map(
            Scope::Moment(id.clone()),
            move |event: UiEvent, window, cx| match &event.kind {
                UiEventKind::CopyMessagePressed => {
                    this.update(cx, |field, cx| {
                        let store = field.store.read(cx).store();
                        if ramflux_desktop_core::projection::conversations::is_visible(store)
                            && let Some(moment) = store.moment(&moment_id)
                            && Some(&moment.context_id) == field.context_id.as_ref()
                            && matches!(&moment.kind, ramflux_desktop_core::MomentKind::Message(p) if !p.tombstone)
                            && let Some(text) = store.body(&moment_id) {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_owned()));
                        }
                    }).ok();
                    None
                }
                UiEventKind::CopyVoiceTranscriptPressed => {
                    this.update(cx, |field, cx| {
                        let store = field.store.read(cx).store();
                        if ramflux_desktop_core::projection::conversations::is_visible(store)
                            && let Some(moment) = store.moment(&moment_id)
                            && Some(&moment.context_id) == field.context_id.as_ref()
                            && let ramflux_desktop_core::MomentKind::Message(p) = &moment.kind
                            && !p.tombstone
                            && let Some(text) = p
                                .voice_transcript
                                .as_deref()
                                .and_then(ramflux_desktop_core::VoiceTranscriptView::ready_text)
                            && !text.is_empty()
                        {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                text.to_owned(),
                            ));
                        }
                    })
                    .ok();
                    None
                }
                // Deleting an own post of an MLS group asks first: the
                // confirmation dialog sends the delete.
                UiEventKind::DeleteForEveryonePressed
                    if moment_id.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX) =>
                {
                    let (group, post) = this
                        .update(cx, |field, cx| {
                            let store = field.store.read(cx).store();
                            let moment = store.moment(&moment_id)?;
                            let group = ramflux_desktop_core::mls_group::group_of(&moment.context_id)?
                                .to_owned();
                            let post = crate::root::intent_map::mls_post_of(store, &moment_id)?;
                            Some((group, post))
                        })
                        .ok()
                        .flatten()?;
                    Some(UiEvent {
                        scope_path: event.scope_path.clone(),
                        kind: UiEventKind::MlsPanelRequested {
                            panel: ramflux_desktop_core::mls_group::MlsPanel::ConfirmDelete {
                                group_id: group,
                                post_id: post,
                            },
                        },
                    })
                }
                // Reply and Edit open in the composer; what it submits is
                // the action (SubmitReply, SubmitEdit), scoped to the
                // conversation.
                UiEventKind::ReplyPressed | UiEventKind::EditPressed => {
                    let edit = matches!(event.kind, UiEventKind::EditPressed);
                    this.update(cx, |field, cx| {
                        let store = field.store.read(cx).store();
                        let Some(moment) = store.moment(&moment_id) else { return };
                        if Some(&moment.context_id) != field.context_id.as_ref() {
                            return;
                        }
                        let method = if edit {
                            ramflux_desktop_core::methods::MESSAGE_EDIT
                        } else {
                            ramflux_desktop_core::methods::MESSAGE_REPLY
                        };
                        if store.unsupported_reason(method).is_some()
                            || store.context(&moment.context_id).is_some_and(|c| {
                                store
                                    .unsupported_reason(&ramflux_desktop_core::methods::in_context(
                                        method, c.kind,
                                    ))
                                    .is_some()
                            })
                        {
                            return;
                        }
                        let text = store.body(&moment_id).filter(|t| !t.is_empty()).map(str::to_owned).unwrap_or_else(|| {
                            match &moment.kind {
                                ramflux_desktop_core::MomentKind::Message(p)
                                    if p.voice_note.is_some() =>
                                {
                                    let dur = p.voice_note.as_ref().map_or(0, |vn| vn.duration_ms);
                                    if dur > 0 {
                                        crate::i18n::tr_args(
                                            "moment.voice_note.with_duration",
                                            &[(
                                                "duration",
                                                &ramflux_desktop_core::format_voice_duration(dur),
                                            )],
                                        )
                                        .to_string()
                                    } else {
                                        tr("moment.voice_note.label").to_string()
                                    }
                                }
                                ramflux_desktop_core::MomentKind::AgentSurface(surface) => {
                                    if !surface.fallback_text.trim().is_empty() {
                                        surface.fallback_text.clone()
                                    } else {
                                        store
                                            .surface(&moment_id)
                                            .and_then(|s| s.fallback_text.clone())
                                            .unwrap_or_else(|| {
                                                tr("moment.kind.agent_surface").to_string()
                                            })
                                    }
                                }
                                _ => store.body(&moment_id).map(str::to_owned).unwrap_or_default(),
                            }
                        });
                        let author: gpui_kit::SharedString = store
                            .participant(&moment.origin)
                            .map_or_else(|| moment.origin.short(), |p| p.display.clone())
                            .into();
                        let excerpt = ramflux_desktop_navigation::row::list_text(&text);
                        let target = moment_id.clone();
                        field.composer.clone().update(cx, |composer, cx| {
                            if edit {
                                composer.edit(target, text, window, cx);
                            } else {
                                composer.reply_to(target, author, excerpt, window, cx);
                            }
                        });
                    })
                    .ok();
                    None
                }
                UiEventKind::ExpandToggled { expanded } => {
                    let expanded = *expanded;
                    this.update(cx, |field, cx| field.set_expanded(&moment_id, expanded, cx)).ok();
                    None
                }
                UiEventKind::FocusMomentRequested { moment_id: target } => {
                    let target = target.clone();
                    this.update(cx, |field, cx| {
                        field.set_expanded(&target, true, cx);
                        field.focus_moment(&target, cx);
                    })
                    .ok();
                    None
                }
                UiEventKind::ActionInvoked { action_id, values, surface_hash, version } => {
                    let (action_id, surface_hash, version) =
                        (action_id.clone(), surface_hash.clone(), *version);
                    let values = values.clone();
                    Some(UiEvent {
                        scope_path: event.scope_path,
                        kind: UiEventKind::ActionInvoked {
                            action_id,
                            values,
                            surface_hash,
                            version,
                        },
                    })
                }
                UiEventKind::ObjectActionPressed {
                    object_id,
                    action:
                        ramflux_desktop_core::ObjectAction::Pull
                        | ramflux_desktop_core::ObjectAction::Retry,
                } if event
                    .block_id()
                    .is_some_and(|b| b.as_str() == crate::moments::VIDEO_OPEN_PULL_BLOCK) =>
                {
                    let object_id = object_id.clone();
                    this.update(cx, |field, _| {
                        field.pending_open_video = Some((object_id, false));
                    })
                    .ok();
                    Some(event)
                }
                _ => Some(event),
            },
        )
    }
}

fn clip_inline_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

fn approval_matches_context(
    store: &Store,
    context_id: &ContextId,
    approval: &AgentApproval,
) -> bool {
    if approval.conversation_id == context_id.as_str() {
        return true;
    }
    let Some(context) = store.context(context_id) else {
        return false;
    };
    if context.kind != ContextKind::Direct {
        return false;
    }
    let me = selectors::self_participant(store);
    let Some(peer_id) = context.participants.iter().find(|pid| Some(*pid) != me.as_ref()) else {
        return false;
    };
    if !approval.conversation_id.is_empty() && approval.conversation_id != peer_id.as_str() {
        return false;
    }
    match (store.agent_for_participant(peer_id), store.agent_of_approval(approval)) {
        (Some(peer_agent), Some(approval_agent)) => {
            peer_agent.agent_anchor == approval_agent.agent_anchor
        }
        _ => {
            peer_id.as_str().strip_prefix("principal-").unwrap_or(peer_id.as_str())
                == approval.agent
        }
    }
}

fn render_inline_agent_approvals(
    handle: &StoreHandle,
    context_id: &ContextId,
    now_ms: i64,
    root_sink: &EventSink,
    cx: &App,
) -> Option<AnyElement> {
    let store = handle.store();
    let owner = handle.active_account()?;
    let pending: Vec<&AgentApproval> = store
        .agent_approvals()
        .iter()
        .filter(|a| {
            a.is_actionable_pending(now_ms)
                && !handle.is_approval_optimistically_decided(&a.approval_id)
                && approval_matches_context(store, context_id, a)
        })
        .collect();
    if pending.is_empty() {
        return None;
    }
    let sink = root_sink.scoped(Scope::Context(context_id.clone()));
    let column = ramflux_desktop_navigation::palette(cx).column_max;
    Some(
        div()
            .id("conversation-agent-approvals")
            .role(Role::Region)
            .aria_label(tr("conversation.approvals.title"))
            .test_support()
            .w_full()
            .px(gpui_kit::rems(24.0 / 15.0))
            .py(space(2.))
            .flex()
            .justify_center()
            .child(v_flex().w_full().max_w(gpui_kit::rems(column / 15.0)).gap(space(2.)).children(
                pending.into_iter().map(|approval| {
                    let agent_name = store
                        .agent_of_approval(approval)
                        .map(|record| record.persona.name.trim())
                        .filter(|name| !name.is_empty())
                        .map_or_else(
                            || tr("dock.approvals.agent_unknown"),
                            |name| clip_inline_text(name, 48).into(),
                        );
                    let known = store.agent_of_approval(approval).is_some();
                    let deny_sink = sink.clone();
                    let allow_sink = sink.clone();
                    let deny_owner = owner.clone();
                    let allow_owner = owner.clone();
                    let deny_id = approval.approval_id.clone();
                    let allow_id = approval.approval_id.clone();
                    h_flex()
                        .id(domain_id("inline-agent-approval", &approval.approval_id))
                        .role(Role::Group)
                        .aria_label(agent_name.clone())
                        .test_support()
                        .w_full()
                        .gap(space(3.))
                        .px(space(3.))
                        .py(space(2.))
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().warning.opacity(0.45))
                        .bg(cx.theme().warning.opacity(0.08))
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(space(0.5))
                                .child(
                                    h_flex()
                                        .gap(space(2.))
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(text_secondary())
                                                .font_semibold()
                                                .truncate()
                                                .child(agent_name),
                                        )
                                        .child(
                                            div()
                                                .text_size(text_caption())
                                                .text_color(cx.theme().muted_foreground)
                                                .child(tr("conversation.approvals.title")),
                                        ),
                                )
                                .when(!approval.tool.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(text_caption())
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(tr_args(
                                                "dock.approvals.agent_tool",
                                                &[("tool", &clip_inline_text(&approval.tool, 48))],
                                            )),
                                    )
                                })
                                .when(!approval.preview.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(text_caption())
                                            .text_color(cx.theme().foreground)
                                            .whitespace_normal()
                                            .child(tr_args(
                                                "dock.approvals.agent_preview",
                                                &[(
                                                    "preview",
                                                    &clip_inline_text(&approval.preview, 160),
                                                )],
                                            )),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .gap(space(2.))
                                .items_center()
                                .child(
                                    Button::new(domain_id(
                                        "inline-agent-approval-deny",
                                        &approval.approval_id,
                                    ))
                                    .small()
                                    .design(ButtonKind::Secondary, cx)
                                    .design_label(tr("dock.approvals.deny"))
                                    .on_click(
                                        move |_, window, cx| {
                                            deny_sink.emit(
                                                UiEventKind::AgentApprovalPressed {
                                                    owner_id: deny_owner.clone(),
                                                    approval_id: deny_id.clone(),
                                                    approved: false,
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    ),
                                )
                                .children(known.then(|| {
                                    Button::new(domain_id(
                                        "inline-agent-approval-allow",
                                        &approval.approval_id,
                                    ))
                                    .small()
                                    .design(ButtonKind::Primary, cx)
                                    .design_label(tr("dock.approvals.allow"))
                                    .on_click(
                                        move |_, window, cx| {
                                            allow_sink.emit(
                                                UiEventKind::AgentApprovalPressed {
                                                    owner_id: allow_owner.clone(),
                                                    approval_id: allow_id.clone(),
                                                    approved: true,
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                })),
                        )
                }),
            ))
            .into_any_element(),
    )
}

impl Render for Conversation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.shared();
        // The cards of the loaded window: any other session is released.
        let loaded_cards: std::collections::BTreeSet<ramflux_desktop_core::SurfaceId> = rows
            .iter()
            .filter_map(|row| row.card.as_ref().map(|card| card.surface_id.clone()))
            .collect();
        self.view.ensure(self.rows.stateful(), window, cx);
        // If the user clicked an undownloaded video and its download just
        // completed while still on this conversation, auto-open it once.
        let auto_open_video = self
            .pending_open_video
            .as_ref()
            .filter(|(id, _)| {
                self.store
                    .read(cx)
                    .store()
                    .object(id)
                    .is_some_and(ramflux_desktop_core::Object::openable)
            })
            .map(|(id, _)| id.clone());
        if let Some(object_id) = auto_open_video
            && let Some(context_id) = self.context_id.clone()
        {
            self.pending_open_video = None;
            let sink = self.root_sink.scoped(Scope::Context(context_id));
            window.defer(cx, move |window, cx| {
                sink.scoped(Scope::Block(ramflux_desktop_core::BlockId::new("object-actions")))
                    .emit(
                        UiEventKind::ObjectActionPressed {
                            object_id,
                            action: ramflux_desktop_core::ObjectAction::Open,
                        },
                        window,
                        cx,
                    );
            });
        }
        // Sequential auto-play: when a voice note finishes naturally (100%),
        // advance to the next chronological voice note in this conversation.
        if let Some(context_id) = self.context_id.clone() {
            let playback = crate::voice_playback::playback_entity(cx);
            if let Some(started_mid) =
                playback.update(cx, |p, _| p.take_started_after_download(&context_id))
                && let Some(cand) = rows.iter().find(|r| r.moment.id == started_mid)
                && let ramflux_desktop_core::MomentKind::Message(p) = &cand.moment.kind
                && !cand.outbound
                && !p.voice_played
            {
                let ctx_sink = self.root_sink.scoped(Scope::Context(context_id.clone()));
                let this_weak = cx.weak_entity();
                window.defer(cx, move |window, cx| {
                    let moment_sink = Self::moment_sink(this_weak, &ctx_sink, &started_mid);
                    moment_sink.emit(UiEventKind::VoiceNotePlayed, window, cx);
                });
            }
            let completed = playback.update(cx, |p, _| p.take_auto_advance(&context_id));
            if let Some(done_id) = completed
                && let Some(pos) = rows.iter().position(|r| r.moment.id == done_id)
            {
                let in_active_call =
                    crate::voice_playback::has_live_call(self.store.read(cx).store());
                let next_voice = rows[pos + 1..].iter().find_map(|cand| {
                    let ramflux_desktop_core::MomentKind::Message(p) = &cand.moment.kind else {
                        return None;
                    };
                    if p.tombstone {
                        return None;
                    }
                    let vn = p.voice_note.as_ref()?;
                    let obj = cand.refs.objects.get(&vn.object_id);
                    let local_path = obj
                        .and_then(|o| o.local_path.clone())
                        .filter(|p| std::path::Path::new(p).is_file());
                    if local_path.is_none() && obj.is_some_and(|o| o.transfer.is_final()) {
                        return None;
                    }
                    let failed = obj.is_some_and(|o| {
                        matches!(o.transfer, ramflux_desktop_core::TransferState::Failed { .. })
                    });
                    let paused = obj.is_some_and(|o| {
                        matches!(o.transfer, ramflux_desktop_core::TransferState::Paused { .. })
                    });
                    let in_flight = obj.is_some_and(|o| {
                        matches!(
                            o.transfer,
                            ramflux_desktop_core::TransferState::Preparing { .. }
                                | ramflux_desktop_core::TransferState::Transferring { .. }
                        )
                    });
                    Some((
                        cand.moment.id.clone(),
                        vn.object_id.clone(),
                        local_path,
                        !cand.outbound && !p.voice_played,
                        failed,
                        paused,
                        in_flight,
                    ))
                });
                if let Some((
                    next_mid,
                    next_oid,
                    next_path,
                    mark_played,
                    failed,
                    paused,
                    in_flight,
                )) = next_voice
                {
                    let outcome = playback.update(cx, |p, cx| {
                        p.start_or_queue(
                            crate::voice_playback::PlayRequest {
                                context_id: context_id.clone(),
                                moment_id: next_mid.clone(),
                                object_id: next_oid.clone(),
                                local_path: next_path,
                                in_active_call,
                                already_in_flight: in_flight,
                            },
                            cx,
                        )
                    });
                    let ctx_sink = self.root_sink.scoped(Scope::Context(context_id));
                    let this_weak = cx.weak_entity();
                    window.defer(cx, move |window, cx| {
                        let moment_sink = Self::moment_sink(this_weak, &ctx_sink, &next_mid);
                        if mark_played && outcome == crate::voice_playback::ToggleOutcome::Playing {
                            moment_sink.emit(UiEventKind::VoiceNotePlayed, window, cx);
                        }
                        if outcome == crate::voice_playback::ToggleOutcome::AwaitingDownload
                            && !in_flight
                        {
                            let action = if failed {
                                ramflux_desktop_core::ObjectAction::Retry
                            } else if paused {
                                ramflux_desktop_core::ObjectAction::Resume
                            } else {
                                ramflux_desktop_core::ObjectAction::Pull
                            };
                            moment_sink
                                .scoped(Scope::Block(ramflux_desktop_core::BlockId::new(
                                    "object-actions",
                                )))
                                .emit(
                                    UiEventKind::ObjectActionPressed {
                                        object_id: next_oid,
                                        action,
                                    },
                                    window,
                                    cx,
                                );
                        }
                    });
                }
            }
        }
        let store = self.store.read(cx).store();
        let context = self.context_id.as_ref().and_then(|id| store.context(id));
        let context_sink =
            self.context_id.clone().map(|id| self.root_sink.scoped(Scope::Context(id)));
        let in_form = self.context_id.is_none() && self.draft.is_some();
        let open_tool = self.open_tool;
        // No conversation chosen: no header rail, no composer, only the
        // empty state.
        let no_selection = self.context_id.is_none() && self.draft.is_none();
        let rail = crate::workspace::DockTool::rail(store, context);
        let switcher = |tools: Vec<crate::workspace::DockTool>| {
            crate::workspace::DockRail::new(open_tool, |tool, window, cx| {
                window.dispatch_action(tool.toggle_action(), cx)
            })
            .tools(tools)
            .into_any_element()
        };
        // Board H01: the header keeps its tools while a panel is open.
        let tools = (!in_form && !no_selection && !rail.is_empty()).then(|| switcher(rail));
        // A new conversation or group form has no header: no tools apply
        // to it yet, so no switcher row is drawn.
        let mls_group = context
            .filter(|c| c.kind == ramflux_desktop_core::ContextKind::MlsGroup)
            .and_then(|c| ramflux_desktop_core::mls_group::group_of(&c.id))
            .map(str::to_owned);
        let header_now = self.store.read(cx).session().map_or_else(wall_clock_now, |s| s.now());
        let header = match (context.filter(|_| mls_group.is_some()), context_sink.clone()) {
            // An MLS group has its own header: no rename, no old group menu.
            (Some(context), Some(sink)) => {
                super::mls_group::chrome::header(store, context, sink, tools, header_now, cx)
            }
            _ => header::render(
                store,
                context,
                context_sink.clone(),
                header::Controls { tools },
                header_now,
                cx,
            ),
        };
        // A read-only MLS group has a banner and no composer (S13).
        let mls_banner = mls_group
            .as_deref()
            .and_then(|g| super::mls_group::chrome::read_only_banner(store, g, cx));
        let mls_banners = mls_group.as_deref().zip(context_sink.clone()).and_then(|(g, sink)| {
            super::mls_group::banners::banners(
                store,
                self.store.clone(),
                g,
                sink,
                self.seek_state(),
                cx,
            )
        });
        let body = match context_sink.filter(|_| !rows.is_empty()) {
            None => {
                if context.is_some_and(ramflux_desktop_core::Context::is_notepad) {
                    let palette = ramflux_desktop_navigation::palette(cx);
                    let empty_title = tr("notepad.empty_title");
                    let empty_body = tr("notepad.empty_body");
                    div()
                        .id("notepad-empty-state")
                        .test_support()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(space(6.))
                        .child(
                            v_flex()
                                .max_w(gpui_kit::rems(420.0 / 15.0))
                                .items_center()
                                .gap(space(3.))
                                .child(crate::assets::notepad_badge(52.0, 26.0, cx))
                                .child(
                                    div()
                                        .id("notepad-empty-title")
                                        .test_support()
                                        .text_center()
                                        .text_size(gpui_kit::rems(palette.size_subheading / 15.0))
                                        .font_semibold()
                                        .text_color(palette.text)
                                        .child(empty_title),
                                )
                                .child(
                                    div()
                                        .id("notepad-empty-body")
                                        .test_support()
                                        .text_center()
                                        .text_size(text_secondary())
                                        .text_color(cx.theme().muted_foreground)
                                        .child(empty_body),
                                ),
                        )
                        .into_any_element()
                } else {
                    let no_contexts = store.contexts().next().is_none();
                    let state = crate::list_state::of(store, Listing::Contexts, no_contexts);
                    let placeholder = if self.context_id.is_some() {
                        None
                    } else {
                        crate::list_state::placeholder(
                            "conversation-list-state",
                            state,
                            "conversation.no_contexts",
                            cx,
                        )
                    };
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(text_secondary())
                        .text_color(cx.theme().muted_foreground)
                        .map(|area| match placeholder {
                            Some(placeholder) => area.child(placeholder),
                            None => area.child(tr(if self.context_id.is_some() {
                                "conversation.empty"
                            } else {
                                "conversation.choose"
                            })),
                        })
                        .into_any_element()
                }
            }
            Some(context_sink) => {
                // Only visible rows render: the per-row view state is looked
                // up in the renderer, not prepared for every row.
                let view = Rc::new(self.view.clone());
                let highlighted = self.highlighted.clone();
                let highlight_focus = self.highlight_focus.clone();
                let this = cx.weak_entity();
                let store = self.store.downgrade();
                let visible = Rc::new(std::cell::RefCell::new(std::collections::BTreeSet::new()));
                let palette = ramflux_desktop_navigation::palette(cx);
                let scrolled_up = self.scroller.read(cx).is_scrolled_up();
                let unread = context.filter(|c| !c.is_notepad()).map_or(0, |c| c.unread);
                let jump_scroller = self.scroller.clone();
                let jump_label = tr("conversation.jump_latest");
                let jump_tip = jump_label.clone();
                let jump_hover = palette.selected;
                let jump_button = scrolled_up.then(|| {
                    let unread_badge = (unread > 0).then(|| {
                        let count: gpui_kit::SharedString =
                            if unread > 99 { "99+".into() } else { unread.to_string().into() };
                        div()
                            .id("conversation-jump-unread")
                            .test_support()
                            .absolute()
                            .top(design_px(-7.0))
                            .inset_end(design_px(-4.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(design_px(18.0))
                            .min_w(design_px(18.0))
                            .px(design_px(5.0))
                            .rounded_full()
                            .bg(palette.badge)
                            .text_color(palette.on_badge)
                            .design_text(
                                style::caption().line(14.0).weight(gpui_kit::FontWeight::SEMIBOLD),
                            )
                            .child(count)
                    });
                    div().absolute().bottom(design_px(16.0)).inset_end(design_px(24.0)).child(
                        gpui_kit::base::Button::new("conversation-jump-to-latest")
                            .relative()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(design_px(36.0))
                            .rounded_full()
                            .bg(palette.overlay)
                            .border_1()
                            .border_color(palette.overlay_border)
                            .shadow_md()
                            .cursor_pointer()
                            .hover(move |s| s.bg(jump_hover))
                            .focus_visible(move |s| s.border_1().border_color(palette.focus))
                            .accessibility_label(jump_label)
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(jump_tip.clone())
                                    .build(window, cx)
                            })
                            .child(
                                gpui_kit::component::Icon::new(
                                    gpui_kit::assets::IconName::ArrowDown,
                                )
                                .small()
                                .text_color(palette.text),
                            )
                            .children(unread_badge)
                            .on_click(move |_, _, cx| {
                                jump_scroller.update(cx, |state, cx| state.scroll_to_end(cx));
                            }),
                    )
                });
                let scroller_el = MessageScroller::new(
                    "conversation",
                    self.scroller.clone(),
                    move |ix, window, cx| {
                        let Some(row) = rows.get(ix) else {
                            return div().into_any_element();
                        };
                        let id = &row.moment.id;
                        if ix == 0 {
                            let (this, id) = (this.clone(), id.clone());
                            window.defer(cx, move |window, cx| {
                                this.update(cx, |field, cx| field.reached_top(&id, window, cx))
                                    .ok();
                            });
                        }
                        if row.is_missing_body() {
                            let (store, id) = (store.clone(), id.clone());
                            cx.defer(move |cx| {
                                store.update(cx, |store, _| store.request_bodies(&[id])).ok();
                            });
                        }
                        if let Some(card) = row.card.as_ref() {
                            // A card on screen is opened (or presented in the app's
                            // locale and theme) once; the store is asked, not drawn.
                            let (store, moment, surface) =
                                (store.clone(), id.clone(), card.surface_id.clone());
                            let (locale, dark) = (crate::i18n::locale(), cx.theme().is_dark());
                            cx.defer(move |cx| {
                                store
                                    .update(cx, |store, cx| {
                                        store.card_on_screen(&moment, &surface, &locale, dark, cx)
                                    })
                                    .ok();
                            });
                        }
                        if ix == 0 {
                            let (store, loaded) = (store.clone(), loaded_cards.clone());
                            cx.defer(move |cx| {
                                store.update(cx, |store, cx| store.card_retain(&loaded, cx)).ok();
                            });
                        }
                        if let ramflux_desktop_core::MomentKind::Message(payload) = &row.moment.kind
                        {
                            visible.borrow_mut().insert(id.clone());
                            let (this_vis, id_vis, visible_vis) =
                                (this.clone(), id.clone(), visible.clone());
                            window.defer(cx, move |window, cx| {
                                this_vis
                                    .update(cx, |field, cx| {
                                        field.ensure_visible_message(
                                            &id_vis,
                                            &visible_vis.borrow(),
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            });
                            // Verify completed sticker bytes on a background thread
                            // (once per `(ObjectId, path)`) so `MomentRow::build_with`
                            // never opens files on the GPUI UI thread.
                            if let [single] = payload.media.as_slice()
                                && ramflux_desktop_core::is_sticker_attachment(single)
                                && let Some(obj) = row.refs.objects.get(&single.object_id)
                                && matches!(
                                    obj.transfer,
                                    ramflux_desktop_core::TransferState::Complete
                                )
                                && let Some(path) = obj.local_path.as_deref()
                                && crate::moments::claim_sticker_verification(
                                    &single.object_id,
                                    path,
                                )
                            {
                                let object_id = single.object_id.clone();
                                let path = path.to_owned();
                                let this_verify = this.clone();
                                cx.spawn(async move |cx| {
                                    let ok = cx
                                        .background_executor()
                                        .spawn(async move {
                                            crate::moments::verify_sticker_file_blocking(
                                                object_id, path,
                                            )
                                        })
                                        .await;
                                    if !ok {
                                        let _ = this_verify.update(cx, |field, cx| {
                                            field.sync_rows(None, cx);
                                        });
                                    }
                                })
                                .detach();
                            }
                            // Auto-pull trusted inbound stickers <= 512 KiB once
                            // (untrusted senders still obey manual tap-to-download).
                            if !row.outbound
                                && crate::moments::is_chromeless_sticker(row, payload)
                                && row
                                    .refs
                                    .people
                                    .get(&row.moment.origin)
                                    .is_some_and(|p| p.contact)
                                && let Some(media) = payload.media.first()
                                && media.size <= ramflux_desktop_core::STICKER_MAX_BYTES
                                && row.refs.objects.get(&media.object_id).is_some_and(|obj| {
                                    obj.direction == ramflux_desktop_core::Direction::Inbound
                                        && matches!(
                                            obj.transfer,
                                            ramflux_desktop_core::TransferState::Queued
                                        )
                                })
                            {
                                let this_pull = this.clone();
                                let moment_id = id.clone();
                                let object_id = media.object_id.clone();
                                window.defer(cx, move |window, cx| {
                                    this_pull
                                        .update(cx, |field, cx| {
                                            field.auto_pull_sticker(
                                                moment_id, object_id, window, cx,
                                            );
                                        })
                                        .ok();
                                });
                            }
                        }
                        let is_highlighted = highlighted.as_ref() == Some(id);
                        let mut state = view.row_state(id, is_highlighted);
                        state.joined =
                            ix.checked_sub(1).and_then(|at| rows.get(at)).is_some_and(|previous| {
                                crate::moments::message_bubble::joins(previous, row)
                            });
                        state.joined_next = rows
                            .get(ix + 1)
                            .is_some_and(|next| crate::moments::message_bubble::joins(row, next));
                        // Joined turns and runs of event lines stack 4 px
                        // apart; anything else keeps the 12 px turn gap.
                        let event_run = crate::moments::is_timeline_event(&row.moment.kind)
                            && rows.get(ix + 1).is_some_and(|next| {
                                crate::moments::is_timeline_event(&next.moment.kind)
                            });
                        let row_gap =
                            if state.joined_next || event_run { space(1.) } else { space(4.) };
                        state.focus = is_highlighted.then(|| highlight_focus.clone());
                        let sink = Self::moment_sink(this.clone(), &context_sink, id);
                        // Design board 02: rows sit in a centred 880 px
                        // reading column.
                        let column = ramflux_desktop_navigation::palette(cx).column_max;
                        div()
                            .w_full()
                            .pb(row_gap)
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .w_full()
                                    .max_w(gpui_kit::rems(column / 15.0))
                                    .child(MomentView::new(row.clone(), sink, state)),
                            )
                            .into_any_element()
                    },
                )
                .jump_button(false)
                // The rows own their spacing (4 px inside a turn or a run of
                // events, 16 px between turns); Kit's default 32 px gap after
                // every row pulled grouped bubbles and events far apart.
                .with_row_style(gpui_kit::StyleRefinement::default().pb(gpui_kit::px(0.)))
                .size_full();
                div()
                    .id("conversation-scroller-host")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(scroller_el)
                    .children(crate::moments::reaction_bar::viewport_bounds_canvas(cx))
                    .children(jump_button)
                    .children(crate::moments::reaction_bar::render_quick_popover(window, cx))
                    .into_any_element()
            }
        };
        let root = self.root.read(cx);
        let strip = (root.host() == ConfirmHost::Workspace).then(|| root.confirm_strip().clone());
        let draft = self.draft.clone().filter(|_| self.context_id.is_none());
        // A transient server rate limit pauses the composer until it clears.
        let now = self.store.read(cx).session().map(|s| s.now()).unwrap_or_default();
        let approval_now_ms =
            self.store.read(cx).session().map_or_else(|| wall_clock_now().0, |s| s.now().0);
        let inline_approvals = self.context_id.as_ref().and_then(|cid| {
            let handle = self.store.read(cx);
            render_inline_agent_approvals(handle, cid, approval_now_ms, &self.root_sink, cx)
        });
        let rate_until = mls_group
            .as_deref()
            .and_then(|g| self.store.read(cx).store().mls_rate_locked_until(g, now));
        self.follow_rate_lock(rate_until, now, cx);
        let paced_until =
            mls_group.as_deref().and_then(|g| self.store.read(cx).store().mls_paced_until(g, now));
        self.follow_paced(paced_until, now, cx);
        let rate_tip = rate_until.filter(|_| mls_banner.is_none()).map(|until| {
            div()
                .id("mls-rate-limit")
                .role(gpui_kit::Role::Status)
                .w_full()
                .px(gpui_kit::rems(24.0 / 15.0))
                .py(space(3.))
                .text_size(text_secondary())
                .text_color(cx.theme().muted_foreground)
                .child(crate::i18n::tr_args(
                    "group.send.rate_limited",
                    &[("time", &crate::i18n::time_of_day(until))],
                ))
        });
        let mls_privacy_delay =
            mls_group.as_deref().filter(|_| mls_banner.is_none()).and_then(|g| {
                super::mls_group::chrome::privacy_delay_strip(
                    self.store.read(cx).store(),
                    g,
                    now,
                    cx,
                )
            });
        let agent_progress = self
            .context_id
            .as_ref()
            .and_then(|cid| self.store.read(cx).store().live_agent_progress(cid, now))
            .map(|progress| {
                let label = match progress.active_tool() {
                    Some(tool) => crate::i18n::tr_args("agent.progress.tool", &[("tool", tool)]),
                    None => tr("agent.progress.thinking"),
                };
                div()
                    .id("agent-progress-banner")
                    .role(gpui_kit::Role::Status)
                    .aria_label(label.clone())
                    .test_support()
                    .w_full()
                    .px(gpui_kit::rems(24.0 / 15.0))
                    .py(space(1.))
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(label)
            });
        let composer = (!no_selection && mls_banner.is_none() && rate_tip.is_none())
            .then(|| self.composer.clone());
        let status = self.status.clone();
        v_flex()
            .id("conversation")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .map(|field| match draft {
                Some(draft) => field.child(draft),
                None if no_selection => field.children(status).child(body),
                None => field.child(header).children(status).children(mls_banners).child(body),
            })
            .children(inline_approvals)
            .children(strip)
            .children(mls_banner)
            .children(rate_tip)
            .children(mls_privacy_delay)
            .children(agent_progress)
            // Board H01: the composer keeps 24 px gutters when the pane is
            // narrower than its reading column (a tool panel open).
            .children(
                composer
                    .map(|composer| div().w_full().px(gpui_kit::rems(24.0 / 15.0)).child(composer)),
            )
    }
}
