// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The composer: the primary input of the conversation field.
//!
//! Two modes: a message ([`UiEventKind::SubmitMessage`], becoming
//! `SendMessage`) or a one-sentence request to an AI participant of the
//! conversation ([`UiEventKind::TaskRequested`], becoming `StartTask`). A
//! request is addressed with a leading mention (`@Orbit …`), else to the
//! participant picked in the command palette, else to the conversation's
//! first AI participant ([`assignee`]); a conversation without one offers
//! no request mode. Both go through the context-scoped sink; the composer
//! never sends anything itself. The mode and the pick are view-local.
//!
//! In a new-conversation draft the composer writes the first message: it
//! submits [`UiEventKind::StartConversationRequested`] for the draft's
//! contact and id through the draft's sink, and keeps the text until the
//! conversation exists (a failed start can be sent again unchanged).
//!
//! The attach button opens the native file picker; the chosen file is
//! checked and staged ([`attachment`]) and sent with Send, before the text.
//!
//! - [`attachment`]: the staged file and its chip.
//! - [`assignee`]: who a request is addressed to.

pub mod assignee;
pub mod attachment;
mod drafts;
pub mod expression;
pub mod mention;
pub mod voice;

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, RopeExt as _, Textarea,
    TextareaState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
};
use ramflux_desktop_core::{
    ContextId, MomentId, ParticipantId, ParticipantKind, UiEventKind, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption};

use assignee::Agent;

use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::file_dialog;
use crate::i18n::{tr, tr_args};
use attachment::Staged;
use expression::{EmojiCategorySelection, ExpressionState, ExpressionTab, StickerPackSelection};

/// What the composer submits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerMode {
    /// A message to the context.
    Message,
    /// A one-sentence request that starts a task.
    Task,
}

/// A reply or an edit the composer is writing instead of a new message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageAction {
    /// A reply that quotes `target`.
    Reply {
        /// The message replied to.
        target: MomentId,
        /// Its author, as shown.
        author: SharedString,
        /// Its text, as one line.
        excerpt: SharedString,
    },
    /// The new text of this account's message `target`.
    Edit {
        /// The edited message.
        target: MomentId,
    },
}

/// The new conversation the composer writes the first message of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftTarget {
    /// The conversation's id.
    pub context_id: ContextId,
    /// The contact.
    pub participant_id: ParticipantId,
}

/// The composer view.
pub struct Composer {
    drafts: drafts::Drafts,
    store: Entity<StoreHandle>,
    input: Entity<TextareaState>,
    sink: Option<EventSink>,
    context: Option<ContextId>,
    picked: Option<ParticipantId>,
    draft: Option<DraftTarget>,
    mode: ComposerMode,
    unavailable: Unavailable,
    staged: Option<Staged>,
    action: Option<MessageAction>,
    expression: ExpressionState,
    mention: mention::MentionState,
    voice: voice::ComposerVoice,
    /// Inline refusal notice when a non-admin non-owner types `@agent /new`
    /// in an MLS group.
    reset_notice: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

/// Why a mode cannot submit on the attached backend (translated reasons).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unavailable {
    /// Why messages cannot be sent here.
    pub message: Option<SharedString>,
    /// Why tasks cannot be started here.
    pub task: Option<SharedString>,
    /// Why files cannot be attached here.
    pub attach: Option<SharedString>,
}

impl Composer {
    /// A composer with no target context, following `store` for the
    /// outcome of a sent attachment.
    pub fn new(store: Entity<StoreHandle>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder(tr("composer.placeholder"))
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                // The send button turns primary once there is text.
                if matches!(event, InputEvent::Change) {
                    this.reset_notice = None;
                    this.clear_voice_notice();
                    this.on_input_changed(window, cx);
                    cx.notify();
                }
                if matches!(event, InputEvent::PressEnter { secondary: false, shift: false }) {
                    let composing = this.input.update(cx, |input, cx| {
                        let marked =
                            gpui_kit::EntityInputHandler::marked_text_range(input, window, cx)
                                .is_some();
                        if marked {
                            gpui_kit::EntityInputHandler::unmark_text(input, window, cx);
                        }
                        marked
                    });
                    if !composing {
                        if this.accept_active_mention(window, cx) {
                            return;
                        }
                        this.submit(window, cx);
                    }
                }
            }),
            cx.observe_in(&input, window, |this, _, window, cx| {
                this.sync_mention_token(window, cx);
            }),
            cx.subscribe_in(&store, window, |this, store, event: &StoreEvent, window, cx| {
                if let StoreEvent::Changed(changes) = event
                    && (changes.is_reset()
                        || !ramflux_desktop_core::projection::conversations::is_visible(
                            store.read(cx).store(),
                        ))
                {
                    this.cancel_voice_recording(cx);
                    this.clear_voice_notice();
                    this.drafts.clear();
                    this.input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.staged = None;
                    this.mention.reset();
                }
                if matches!(event, StoreEvent::Changed(_)) {
                    let source = store.read(cx).store();
                    this.drafts.prune(source, this.draft.as_ref().map(|draft| &draft.context_id));
                    if this.context.as_ref().is_some_and(|id| source.context(id).is_none()) {
                        this.input.update(cx, |input, cx| input.set_value("", window, cx));
                        this.mention.reset();
                    }
                    let next = this.staged.as_ref().and_then(|s| s.observe(store.read(cx).store()));
                    if let Some(next) = next {
                        this.staged = next;
                        cx.notify();
                    }
                    if this.active_mls_group(cx).is_some() {
                        cx.notify();
                    }
                }
            }),
            crate::i18n::observe_locale(window, cx, |this, window, cx| {
                this.set_placeholder(window, cx);
            }),
        ];
        Self {
            drafts: drafts::Drafts::default(),
            store,
            input,
            sink: None,
            context: None,
            picked: None,
            draft: None,
            mode: ComposerMode::Message,
            unavailable: Unavailable::default(),
            staged: None,
            action: None,
            expression: ExpressionState::default(),
            mention: mention::MentionState::default(),
            voice: voice::ComposerVoice::default(),
            reset_notice: None,
            _subscriptions: subscriptions,
        }
    }

    /// Targets a context through its scoped sink, or nothing. A new
    /// context starts in message mode, with no staged file, no draft and
    /// no picked AI participant.
    pub fn set_sink(
        &mut self,
        context: Option<ContextId>,
        sink: Option<EventSink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context != context || self.draft.is_some() {
            self.cancel_voice_recording(cx);
            self.clear_voice_notice();
            if let Some(prev_group) =
                self.context.as_ref().and_then(ramflux_desktop_core::mls_group::group_of)
            {
                self.store.read(cx).store().mls_mentions_spent(prev_group);
            }
            self.action = None;
            self.mention.reset();
            self.save_draft(cx);
            let text =
                context.as_ref().and_then(|id| self.drafts.get(id)).cloned().unwrap_or_default();
            self.input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        self.sink = sink;
        self.context = context;
        self.picked = None;
        self.draft = None;
        self.staged = None;
        self.expression.open = false;
        self.reset_notice = None;
        self.set_mode(ComposerMode::Message, window, cx);
        self.set_placeholder(window, cx);
        cx.notify();
    }

    /// Writes the first message of a new conversation through the draft's
    /// `sink`.
    pub fn set_draft(
        &mut self,
        draft: DraftTarget,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.draft.as_ref().map(|draft| &draft.context_id).or(self.context.as_ref())
            != Some(&draft.context_id);
        self.cancel_voice_recording(cx);
        self.clear_voice_notice();
        if changed {
            if let Some(prev_group) =
                self.context.as_ref().and_then(ramflux_desktop_core::mls_group::group_of)
            {
                self.store.read(cx).store().mls_mentions_spent(prev_group);
            }
            self.mention.reset();
            self.save_draft(cx);
            let text = self.drafts.get(&draft.context_id).cloned().unwrap_or_default();
            self.input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        self.sink = Some(sink);
        self.context = None;
        self.picked = None;
        self.draft = Some(draft);
        self.staged = None;
        self.expression.open = false;
        self.reset_notice = None;
        self.set_mode(ComposerMode::Message, window, cx);
        self.set_placeholder(window, cx);
        cx.notify();
    }

    fn save_draft(&mut self, cx: &App) {
        if matches!(self.action, Some(MessageAction::Edit { .. })) {
            return;
        }
        if let Some(id) =
            self.draft.as_ref().map(|draft| &draft.context_id).or(self.context.as_ref())
        {
            if self.draft.is_none() && self.store.read(cx).store().context(id).is_none() {
                self.drafts.remove(id);
                return;
            }
            let text = self.input.read(cx).value().to_string();
            if text.is_empty() {
                self.drafts.remove(id);
            } else {
                self.drafts.insert(id.clone(), text);
            }
        }
    }

    /// Quotes `target` in the next message (Reply in a message's menu).
    pub fn reply_to(
        &mut self,
        target: MomentId,
        author: SharedString,
        excerpt: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft.is_some() || self.context.is_none() {
            return;
        }
        if matches!(self.action, Some(MessageAction::Edit { .. })) {
            let restored = self
                .context
                .as_ref()
                .and_then(|id| self.drafts.get(id).cloned())
                .unwrap_or_default();
            self.input.update(cx, |input, cx| input.set_value(restored, window, cx));
        }
        self.set_mode(ComposerMode::Message, window, cx);
        self.action = Some(MessageAction::Reply { target, author, excerpt });
        self.focus(window, cx);
        cx.notify();
    }

    /// Writes the new text of this account's message `target`, starting
    /// from `text` (Edit in a message's menu).
    pub fn edit(
        &mut self,
        target: MomentId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft.is_some() || self.context.is_none() {
            return;
        }
        self.save_draft(cx);
        self.set_mode(ComposerMode::Message, window, cx);
        self.staged = None;
        self.action = Some(MessageAction::Edit { target });
        self.input.update(cx, |input, cx| input.set_value(text, window, cx));
        self.focus(window, cx);
        cx.notify();
    }

    /// Stops the reply or edit being written (Escape, or the close
    /// button); an edit's text is dropped and any saved draft is restored.
    pub fn cancel_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(action) = self.action.take() {
            if matches!(action, MessageAction::Edit { .. }) {
                let restored = self
                    .context
                    .as_ref()
                    .and_then(|id| self.drafts.get(id).cloned())
                    .unwrap_or_default();
                self.input.update(cx, |input, cx| input.set_value(restored, window, cx));
            }
            cx.notify();
        }
    }

    /// The reply or edit being written, if any.
    pub fn action(&self) -> Option<&MessageAction> {
        self.action.as_ref()
    }

    /// The draft the composer writes for, if any.
    pub fn draft(&self) -> Option<&DraftTarget> {
        self.draft.as_ref()
    }

    /// Records which modes the backend cannot perform; their controls are
    /// shown disabled with the reason.
    pub fn set_unavailable(&mut self, unavailable: Unavailable, cx: &mut Context<Self>) {
        if self.unavailable != unavailable {
            self.unavailable = unavailable;
            cx.notify();
        }
    }

    /// Why the current mode cannot submit, if it cannot.
    pub fn unavailable_reason(&self) -> Option<&SharedString> {
        match self.mode {
            ComposerMode::Message => self.unavailable.message.as_ref(),
            ComposerMode::Task => self.unavailable.task.as_ref(),
        }
    }

    /// The text input, for focus and tests.
    pub fn input(&self) -> &Entity<TextareaState> {
        &self.input
    }

    /// The current mode.
    pub fn mode(&self) -> ComposerMode {
        self.mode
    }

    /// The staged file, for tests.
    pub fn staged(&self) -> Option<&Staged> {
        self.staged.as_ref()
    }

    /// Clears the text.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) =
            self.draft.as_ref().map(|draft| &draft.context_id).or(self.context.as_ref())
        {
            self.drafts.remove(id);
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// Switches between message and task mode (a draft is message only,
    /// and a conversation without an AI participant has nobody to ask).
    pub fn set_mode(&mut self, mode: ComposerMode, window: &mut Window, cx: &mut Context<Self>) {
        let nobody = mode == ComposerMode::Task && self.agents(cx).is_empty();
        if self.mode == mode || (self.draft.is_some() && mode == ComposerMode::Task) || nobody {
            return;
        }
        self.mode = mode;
        self.set_placeholder(window, cx);
        cx.notify();
    }

    /// Addresses requests to `agent` (from the command palette) and
    /// switches to request mode.
    pub fn ask(&mut self, agent: ParticipantId, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = Some(agent);
        self.set_mode(ComposerMode::Task, window, cx);
        self.set_placeholder(window, cx);
        self.focus(window, cx);
        cx.notify();
    }

    /// The AI participants of the shown conversation.
    pub fn agents(&self, cx: &App) -> Vec<Agent> {
        self.context
            .as_ref()
            .map(|c| assignee::agents(self.store.read(cx).store(), c))
            .unwrap_or_default()
    }

    /// Why there is nobody to ask: a member whose kind nothing reported
    /// (added by id: only a contact card says what kind of party it is)
    /// may be an AI participant, but a task is never addressed on a guess.
    pub fn no_agent_reason(&self, cx: &App) -> SharedString {
        let store = self.store.read(cx).store();
        let me = selectors::self_participant(store);
        let unknown = self.context.as_ref().and_then(|c| {
            selectors::participants(store, c)
                .into_iter()
                .find(|p| Some(&p.id) != me.as_ref() && p.kind == ParticipantKind::Unknown)
        });
        match unknown {
            Some(p) => tr_args("composer.kind_unknown", &[("name", &p.display)]),
            None => tr("composer.no_agent"),
        }
    }

    /// Whether a member's kind is unknown (it may be an agent, so the
    /// receiver line stays to say why a task cannot be asked of it).
    fn has_unknown_member(&self, cx: &App) -> bool {
        let store = self.store.read(cx).store();
        let me = selectors::self_participant(store);
        self.context.as_ref().is_some_and(|c| {
            selectors::participants(store, c)
                .into_iter()
                .any(|p| Some(&p.id) != me.as_ref() && p.kind == ParticipantKind::Unknown)
        })
    }

    /// The AI participant a request without a mention goes to.
    pub fn addressee(&self, cx: &App) -> Option<Agent> {
        let agents = self.agents(cx);
        assignee::resolve(&agents, self.picked.as_ref(), "").map(|(a, _)| a.clone())
    }

    fn set_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_notepad = self.context.as_ref().is_some_and(|cid| {
            ramflux_desktop_core::is_notepad_id(cid)
                || self
                    .store
                    .read(cx)
                    .store()
                    .context(cid)
                    .is_some_and(ramflux_desktop_core::Context::is_notepad)
        });
        let placeholder = match (self.mode, &self.draft) {
            (ComposerMode::Task, _) => match self.addressee(cx) {
                Some(agent) => tr_args("composer.ask_placeholder", &[("name", &agent.name)]),
                None => tr("composer.task_placeholder"),
            },
            (ComposerMode::Message, Some(_)) => tr("composer.first_placeholder"),
            (ComposerMode::Message, None) if is_notepad => tr("notepad.composer_placeholder"),
            (ComposerMode::Message, None) => tr("composer.placeholder"),
        };
        self.input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
    }

    /// Opens the native file picker; the chosen files are staged.
    pub fn pick_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        file_dialog::open_files(
            tr("composer.attach.prompt"),
            window,
            cx,
            move |paths, window, cx| {
                this.update(cx, |composer, cx| composer.attach_chosen_all(&paths, window, cx)).ok();
            },
        );
    }

    /// Stages the file the picker returned (checked against the send limit
    /// at once).
    pub fn attach_chosen(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.attach_chosen_all(&[path.to_owned()], window, cx);
    }

    /// Stages the files the picker returned: pictures and videos as one
    /// album (up to 16), any other single file as a file.
    pub fn attach_chosen_all(&mut self, paths: &[String], _: &mut Window, cx: &mut Context<Self>) {
        self.staged = Some(Staged::check_all(paths));
        cx.notify();
    }

    /// Applies a choice made on a staged item's notice ("Send as file" or
    /// "Remove").
    pub fn staged_item_action(&mut self, action: attachment::ItemAction, cx: &mut Context<Self>) {
        if let Some(staged) = self.staged.take() {
            self.staged = staged.apply(action);
            cx.notify();
        }
    }

    /// Removes the staged file without sending it.
    pub fn remove_staged(&mut self, cx: &mut Context<Self>) {
        if self.staged.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the Expression Popover (Stickers / Emoji) is currently open.
    pub fn expression_open(&self) -> bool {
        self.expression.open
    }

    /// Opens or closes the Expression Popover.
    pub fn set_expression_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let next = open && self.sink.is_some();
        if self.expression.open != next {
            self.expression.open = next;
            cx.notify();
        }
    }

    /// Toggles the Expression Popover open or closed.
    pub fn toggle_expression(&mut self, cx: &mut Context<Self>) {
        self.set_expression_open(!self.expression.open, cx);
    }

    /// Active Expression Popover tab.
    pub fn expression_tab(&self) -> ExpressionTab {
        self.expression.tab
    }

    /// Switches the active Expression Popover tab (`Stickers` or `Emoji`).
    pub fn set_expression_tab(&mut self, tab: ExpressionTab, cx: &mut Context<Self>) {
        if self.expression.tab != tab {
            self.expression.tab = tab;
            cx.notify();
        }
    }

    /// Switches the active sticker pack selector in the Expression Popover.
    pub fn set_sticker_pack(&mut self, pack: StickerPackSelection, cx: &mut Context<Self>) {
        if self.expression.sticker_pack != pack {
            self.expression.sticker_pack = pack;
            cx.notify();
        }
    }

    /// Switches the active emoji category in the Expression Popover.
    pub fn set_emoji_category(&mut self, category: EmojiCategorySelection, cx: &mut Context<Self>) {
        if self.expression.emoji_category != category {
            self.expression.emoji_category = category;
            cx.notify();
        }
    }

    /// Recently sent `(pack_id, sticker_id)` pairs, most recent first.
    pub fn recent_stickers(&self) -> &[(String, String)] {
        self.expression.recent_stickers.items()
    }

    /// Recently inserted Unicode emojis, most recent first.
    pub fn recent_emojis(&self) -> &[String] {
        self.expression.recent_emojis.items()
    }

    /// Inserts `emoji` at the composer cursor and records it in recent emojis.
    pub fn insert_emoji(&mut self, emoji: &str, window: &mut Window, cx: &mut Context<Self>) {
        if emoji.is_empty() || self.sink.is_none() {
            return;
        }
        self.expression.recent_emojis.record(emoji.to_owned());
        self.input.update(cx, |input, cx| input.insert(emoji.to_owned(), window, cx));
        cx.notify();
    }

    /// Sends a curated bundled sticker immediately, bypassing the attachment
    /// staging bar, and records it in recent stickers.
    pub fn send_sticker(
        &mut self,
        pack_id: &str,
        sticker_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sink) = self.sink.clone() else {
            return;
        };
        if self.draft.is_some()
            || self.mode != ComposerMode::Message
            || self.unavailable.message.is_some()
            || self.unavailable.attach.is_some()
        {
            return;
        }
        let Some(entry) = crate::stickers::StickerCatalog::bundled().sticker(pack_id, sticker_id)
        else {
            return;
        };
        self.expression.recent_stickers.record((pack_id.to_owned(), sticker_id.to_owned()));
        self.expression.open = false;
        sink.emit(
            UiEventKind::SendSticker {
                file_name: entry.wire_file_name(),
                payload_base64: ramflux_desktop_core::encode_base64url(entry.bytes()),
                thumb_base64: ramflux_desktop_core::encode_base64url(entry.thumb_bytes()),
                width: entry.width,
                height: entry.height,
                thumb_width: crate::stickers::STICKER_THUMB_WIDTH,
                thumb_height: crate::stickers::STICKER_THUMB_HEIGHT,
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// Emits the staged file (if ready), then the current text as a
    /// message or a task request, and clears the input. In a draft, emits
    /// the first message and keeps the text.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sink) = self.sink.clone() else {
            return;
        };
        if self.unavailable_reason().is_some() {
            return;
        }
        let text = self.input.read(cx).value().trim().to_owned();
        if let Some(group_id) =
            self.context.as_ref().and_then(ramflux_desktop_core::mls_group::group_of)
        {
            self.sync_recorded_mentions_for_text(group_id, &text, cx);
        }
        self.mention.dismissed_at = None;
        self.mention.last_token = None;
        self.mention.selected_index = 0;
        if let Some(draft) = self.draft.clone() {
            if !text.is_empty() {
                sink.emit(
                    UiEventKind::StartConversationRequested {
                        context_id: draft.context_id,
                        participant_id: draft.participant_id,
                        text,
                    },
                    window,
                    cx,
                );
            }
            return;
        }
        if let Some(action) = self.action.clone() {
            if text.is_empty() {
                return;
            }
            let is_edit = matches!(action, MessageAction::Edit { .. });
            let kind = match action {
                MessageAction::Reply { target, .. } => UiEventKind::SubmitReply { target, text },
                MessageAction::Edit { target } => UiEventKind::SubmitEdit { target, text },
            };
            self.action = None;
            if is_edit {
                let restored = self
                    .context
                    .as_ref()
                    .and_then(|id| self.drafts.get(id).cloned())
                    .unwrap_or_default();
                self.input.update(cx, |input, cx| input.set_value(restored, window, cx));
            } else {
                if let Some(id) = self.context.as_ref() {
                    self.drafts.remove(id);
                }
                self.input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            sink.emit(kind, window, cx);
            cx.notify();
            return;
        }
        let album = self.staged.as_ref().and_then(Staged::album_send);
        if let Some(send) = album.filter(|_| self.mode == ComposerMode::Message) {
            if self.unavailable.attach.is_some() {
                return;
            }
            // Items that cannot be cleaned stay with their notice; nothing
            // else to send leaves the composer as it is.
            if !send.sends() && text.is_empty() {
                return;
            }
            let sent = self.staged.as_ref().and_then(|s| s.sent(self.store.read(cx).store()));
            self.staged = if send.kept.is_empty() {
                sent
            } else {
                Some(Staged::Album { items: send.kept.clone() })
            };
            if let Some(id) = self.context.as_ref() {
                self.drafts.remove(id);
            }
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
            // An album carries the text as its caption: one message. Without
            // an album the text goes as its own message.
            if send.album.is_empty() {
                if !text.is_empty() {
                    sink.emit(UiEventKind::SubmitMessage { text }, window, cx);
                }
            } else {
                sink.emit(
                    UiEventKind::AttachMedia { paths: send.album, caption: text },
                    window,
                    cx,
                );
            }
            // Then, each its own message: animated pictures over the cap
            // (cleaned on the way), and the originals the person chose.
            for path in send.cleaned_files {
                let event = UiEventKind::AttachMedia { paths: vec![path], caption: String::new() };
                sink.emit(event, window, cx);
            }
            for path in send.originals {
                sink.emit(UiEventKind::AttachFile { path }, window, cx);
            }
            cx.notify();
            return;
        }
        let file = self.staged.as_ref().and_then(Staged::ready_path).map(str::to_owned);
        if let Some(path) = file.filter(|_| self.mode == ComposerMode::Message) {
            if self.unavailable.attach.is_some() {
                return;
            }
            let sent = self.staged.as_ref().and_then(|s| s.sent(self.store.read(cx).store()));
            self.staged = sent;
            sink.emit(UiEventKind::AttachFile { path }, window, cx);
            cx.notify();
        }
        if text.is_empty() {
            return;
        }
        if self.mode == ComposerMode::Message
            && let Some(context) = self.context.as_ref()
            && let Some(group_id) = ramflux_desktop_core::mls_group::group_of(context)
            && let Some(target) = self.intercept_mls_agent_reset(group_id, &text, cx)
        {
            match target {
                Ok((anchor, display)) => {
                    self.reset_notice = None;
                    self.drafts.remove(context);
                    self.input.update(cx, |input, cx| input.set_value("", window, cx));
                    sink.emit(
                        UiEventKind::MlsPanelRequested {
                            panel: ramflux_desktop_core::mls_group::MlsPanel::ConfirmResetAgent {
                                group_id: group_id.to_owned(),
                                anchor: ramflux_desktop_core::mls_group::OpaqueId::new(anchor),
                                display,
                            },
                        },
                        window,
                        cx,
                    );
                }
                Err(notice) => {
                    self.reset_notice = Some(notice);
                }
            }
            cx.notify();
            return;
        }
        let kind = match self.mode {
            ComposerMode::Message => UiEventKind::SubmitMessage { text },
            ComposerMode::Task => {
                let agents = self.agents(cx);
                let Some((agent, text)) = assignee::resolve(&agents, self.picked.as_ref(), &text)
                else {
                    return;
                };
                if text.is_empty() {
                    return;
                }
                UiEventKind::TaskRequested { assignee: agent.id.clone(), text }
            }
        };
        if let Some(id) = self.context.as_ref() {
            self.drafts.remove(id);
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        sink.emit(kind, window, cx);
    }
}

impl Render for Composer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.sink.is_some();
        let reason = self.unavailable_reason().cloned();
        let can_send = enabled && reason.is_none();
        let nobody = enabled && self.draft.is_none() && self.agents(cx).is_empty();
        let task_reason =
            self.unavailable.task.clone().or_else(|| nobody.then(|| self.no_agent_reason(cx)));
        let in_draft = self.draft.is_some();
        let attach_reason = if in_draft {
            Some(tr("composer.attach.after_start"))
        } else {
            self.unavailable.attach.clone()
        };
        let chip = self.staged.as_ref().map(|staged| {
            let this = cx.weak_entity();
            let on_item: attachment::OnItem = std::rc::Rc::new(move |action, _, cx| {
                this.update(cx, |composer, cx| composer.staged_item_action(action, cx)).ok();
            });
            attachment::chip(
                staged,
                cx.listener(|this, _, _, cx| this.remove_staged(cx)),
                on_item,
                cx,
            )
        });
        let palette = ramflux_desktop_navigation::palette(cx);
        // Board 04: a task request's send button names the addressee.
        let ask_name = (self.mode == ComposerMode::Task)
            .then(|| self.addressee(cx).map(|agent| agent.name))
            .flatten();
        let send_label = match (self.mode, &ask_name) {
            (ComposerMode::Task, Some(name)) => tr_args("composer.ask_send", &[("name", name)]),
            (ComposerMode::Task, None) => tr("composer.start"),
            (ComposerMode::Message, _) => tr("composer.send"),
        };
        // Design 04: where the conversation has an agent, a receiver line
        // above the field names it and switches between a plain message
        // and a task request (which still waits for an explicit start).
        let has_text = !self.input.read(cx).value().trim().is_empty() || self.staged.is_some();
        let agents = self.agents(cx);
        let can_ask = (!agents.is_empty() || self.has_unknown_member(cx)) && !in_draft;
        // Direct Agent conversations use the standard message composer directly
        // without a task-vs-message mode split or receiver bar. Group chats keep
        // the mode icon and show the receiver line only while composing a task.
        let direct = {
            let store = self.store.read(cx).store();
            self.context
                .as_ref()
                .and_then(|id| store.context(id))
                .is_some_and(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
        };
        let task_mode = self.mode == ComposerMode::Task;
        let mode_icon = (can_ask && !direct && !task_mode).then(|| {
            Button::new("composer-mode")
                .ghost()
                .small()
                .icon(gpui_kit::assets::IconName::ListChecks)
                .accessibility_label(tr("composer.task_mode"))
                .tooltip(task_reason.clone().unwrap_or_else(|| tr("composer.task_mode")))
                .disabled(!enabled || task_reason.is_some())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.set_mode(ComposerMode::Task, window, cx);
                }))
        });
        let receiver = (can_ask && !direct && task_mode).then(|| {
            let name = self
                .picked
                .as_ref()
                .and_then(|id| agents.iter().find(|a| &a.id == id))
                .or(agents.first())
                .map(|a| a.name.clone())
                .unwrap_or_default();
            let task = self.mode == ComposerMode::Task;
            v_flex()
                .id("composer-receiver")
                .test_support()
                .gap(space(1.))
                .child(
                    h_flex()
                        .gap(space(2.))
                        .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                        .child(div().text_color(palette.secondary).child(tr("composer.receiver")))
                        .child(div().child(name))
                        .child(
                            Button::new("composer-mode")
                                .design_secondary(cx)
                                .xsmall()
                                .border_color(palette.line)
                                .selected(task)
                                .toggled(task)
                                .design_label(tr(if task {
                                    "composer.mode_task"
                                } else {
                                    "composer.mode_message"
                                }))
                                .accessibility_label(tr("composer.task_mode"))
                                .tooltip(
                                    task_reason.clone().unwrap_or_else(|| tr("composer.task_mode")),
                                )
                                .design_disabled(!enabled || (task_reason.is_some() && !task), cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let next = match this.mode {
                                        ComposerMode::Message => ComposerMode::Task,
                                        ComposerMode::Task => ComposerMode::Message,
                                    };
                                    this.set_mode(next, window, cx);
                                })),
                        ),
                )
                .when(task, |line| {
                    line.child(
                        div()
                            .text_size(gpui_kit::rems(palette.size_meta / 15.0))
                            .text_color(palette.secondary)
                            .child(tr("composer.task_help")),
                    )
                })
        });
        let expression_state = self.expression.clone();
        let can_send_sticker =
            can_send && !in_draft && attach_reason.is_none() && self.mode == ComposerMode::Message;
        let sticker_disabled_reason = if self.mode == ComposerMode::Task {
            Some(tr("composer.expression.stickers_unavailable"))
        } else {
            attach_reason.clone().or_else(|| reason.clone())
        };
        let expression_this = cx.weak_entity();
        let expression_toggle = cx.weak_entity();
        let expression_popover =
            gpui_kit::component::popover::Popover::new("composer-expression-popover")
                .anchor(gpui_kit::Anchor::BottomLeft)
                .offset(gpui_kit::px(8.0))
                .open(self.expression.open && enabled)
                .on_open_change(move |open, _, cx| {
                    expression_toggle
                        .update(cx, |composer, cx| composer.set_expression_open(*open, cx))
                        .ok();
                })
                .trigger(
                    Button::new("composer-expression")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::FaceSlightlySmiling)
                        .accessibility_label(tr("composer.expression.label"))
                        .tooltip(tr("composer.expression.label"))
                        .disabled(!enabled),
                )
                .content(move |_, _, cx| {
                    expression::render_panel(
                        &expression_this,
                        &expression_state,
                        can_send_sticker,
                        sticker_disabled_reason.clone(),
                        cx,
                    )
                });
        let show_mic = !has_text
            && self.mode == ComposerMode::Message
            && !matches!(self.action, Some(MessageAction::Edit { .. }))
            && if in_draft { can_send } else { attach_reason.is_none() };
        let right_action = if show_mic {
            Button::new("composer-voice-record")
                .ghost()
                .bg(palette.surface)
                .text_color(palette.secondary)
                .small()
                .icon(
                    gpui_kit::component::Icon::new(IconName::Mic)
                        .small()
                        .text_color(palette.secondary),
                )
                .rounded(gpui_kit::px(palette.radius_xl))
                .accessibility_label(tr("composer.voice.record"))
                .tooltip(tr("composer.voice.record"))
                .disabled(!can_send)
                .on_click(cx.listener(|this, _, window, cx| this.start_voice_recording(window, cx)))
        } else {
            Button::new("composer-send")
                .design_primary(cx)
                // Design: a quiet surface button with a visible muted arrow until there is text.
                .when(!has_text, |button| {
                    button.ghost().bg(palette.surface).text_color(palette.secondary)
                })
                .small()
                .icon(
                    gpui_kit::component::Icon::new(IconName::ArrowUp)
                        .small()
                        .text_color(if has_text { palette.on_primary } else { palette.secondary }),
                )
                .when(ask_name.is_some(), |button| button.design_label(send_label.clone()))
                .rounded(gpui_kit::px(palette.radius_xl))
                .accessibility_label(send_label.clone())
                .tooltip(send_label)
                .disabled(!can_send)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        };
        let row = if self.is_recording_voice() {
            self.render_voice_recording_bar(can_send, cx).into_any_element()
        } else {
            h_flex()
                .items_center()
                .w_full()
                .gap(space(2.))
                .child(
                    Button::new("composer-attach")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::Paperclip)
                        .accessibility_label(tr("composer.attach.label"))
                        .tooltip(
                            attach_reason.clone().unwrap_or_else(|| tr("composer.attach.label")),
                        )
                        .disabled(
                            !enabled || attach_reason.is_some() || self.mode == ComposerMode::Task,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.pick_file(window, cx))),
                )
                .child(expression_popover)
                .children(mode_icon)
                .child(
                    div().id("composer-input").test_support().flex_1().min_w_0().child(
                        // The design's composer is one bordered field: the editor
                        // itself draws no second box.
                        Textarea::new(&self.input)
                            .aria_label(tr("composer.label"))
                            .appearance(false)
                            .bordered(false)
                            .text_size(gpui_kit::rems(palette.size_body / 15.0))
                            .disabled(!enabled),
                    ),
                )
                .child(right_action)
                .into_any_element()
        };
        // A reply quotes its message with the design's quote excerpt (the
        // same component as in the bubble); an edit names itself.
        let action_line = self.action.as_ref().map(|action| {
            let (label, quote) = match action {
                MessageAction::Reply { author, excerpt, .. } => (
                    tr_args("composer.reply.to", &[("name", author)]),
                    Some(crate::moments::reply_quote::reply_quote(
                        author.clone(),
                        excerpt.clone(),
                        false,
                        cx,
                    )),
                ),
                MessageAction::Edit { .. } => (tr("composer.edit.label"), None),
            };
            h_flex()
                .id("composer-action")
                .test_support()
                .aria_label(label.clone())
                .w_full()
                .min_w_0()
                .items_center()
                .gap(space(2.))
                .child(div().flex_1().min_w_0().overflow_hidden().children(quote).when(
                    matches!(action, MessageAction::Edit { .. }),
                    |line| {
                        line.text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                            .text_color(palette.secondary)
                            .child(label.clone())
                    },
                ))
                .child(
                    Button::new("composer-action-cancel")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(tr("composer.action.cancel"))
                        .tooltip(tr("composer.action.cancel"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.cancel_action(window, cx)),
                        ),
                )
        });
        // A send the SDK refused for a contact's identity change that waits:
        // the message stays failed with its text, and the prompt asks the user
        // to review the change. Sending stays possible; the SDK refuses again
        // until the change is accepted.
        let blocked = {
            let store = self.store.read(cx).store();
            self.context.as_ref().and_then(|context| store.send_blocked(context)).and_then(
                |(participant, _)| {
                    store
                        .participant(participant)
                        .filter(|p| p.identity.is_changed())
                        .map(|p| (p.id.clone(), p.display.clone()))
                },
            )
        };
        let identity_prompt = blocked.map(|(participant_id, name)| {
            let text = tr_args("identity.send.blocked", &[("name", &name)]);
            let sink = self.sink.clone();
            h_flex()
                .id("composer-identity")
                .role(gpui_kit::Role::Alert)
                .aria_label(text.clone())
                .test_support()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(space(2.))
                .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                .text_color(crate::tone::text(cx.theme().danger, cx))
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    Button::new("composer-identity-review")
                        .small()
                        .design_secondary(cx)
                        .design_label(tr("identity.changed.review"))
                        .on_click(move |_, window, cx| {
                            if let Some(sink) = &sink {
                                sink.emit(
                                    UiEventKind::ReviewIdentityPressed {
                                        participant_id: participant_id.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            }
                        }),
                )
        });
        // Design board 02: the composer region is the 880 px reading column,
        // 8 px above and 16 px below.
        let mention_candidates = self.active_mention_candidates(cx);
        let mention_this = cx.weak_entity();
        v_flex()
            .id("composer")
            .test_support()
            .relative()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.move_mention_selection(-1, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.move_mention_selection(1, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                if !action.shift && !action.secondary {
                    if this.is_recording_voice() {
                        this.submit_voice_recording(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.accept_active_mention(window, cx) {
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.accept_active_mention(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.is_recording_voice() {
                    this.cancel_voice_recording(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.dismiss_active_mention(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                if this.is_recording_voice() {
                    let mods = event.keystroke.modifiers;
                    let plain = !mods.control && !mods.alt && !mods.platform && !mods.function;
                    if plain && event.keystroke.key == "escape" {
                        this.cancel_voice_recording(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if plain && !mods.shift && event.keystroke.key == "enter" {
                        this.submit_voice_recording(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                if this.handle_mention_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    if this.is_recording_voice() {
                        this.cancel_voice_recording(cx);
                        cx.stop_propagation();
                    } else if this.dismiss_active_mention(cx) {
                        cx.stop_propagation();
                    } else if this.expression.open {
                        this.set_expression_open(false, cx);
                        cx.stop_propagation();
                    } else if this.action.is_some() {
                        this.cancel_action(window, cx);
                        cx.stop_propagation();
                    }
                }
            }))
            .w_full()
            .max_w(gpui_kit::rems(palette.column_max / 15.0))
            .mx_auto()
            .gap(space(1.))
            .pt(space(2.))
            .pb(gpui_kit::rems(16.0 / 15.0))
            .when(!mention_candidates.is_empty(), |col| {
                col.child(
                    div()
                        .absolute()
                        .bottom_full()
                        .inset_start(gpui_kit::px(0.))
                        .inset_end(gpui_kit::px(0.))
                        .mb(space(1.))
                        .child(mention::render_popover(
                            &mention_this,
                            &mention_candidates,
                            self.mention.selected_index,
                            cx,
                        )),
                )
            })
            .children(identity_prompt)
            .when_some(self.reset_notice.clone(), |col, notice| {
                col.child(
                    div()
                        .id("composer-reset-notice")
                        .role(gpui_kit::Role::Alert)
                        .aria_label(notice.clone())
                        .test_support()
                        .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                        .text_color(crate::tone::text(cx.theme().danger, cx))
                        .child(notice),
                )
            })
            .when_some(self.voice_notice().cloned(), |col, notice| {
                let is_err = notice.is_error();
                let label = notice.text();
                col.child(
                    div()
                        .id("composer-voice-notice")
                        .role(if is_err { gpui_kit::Role::Alert } else { gpui_kit::Role::Status })
                        .aria_label(label.clone())
                        .test_support()
                        .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                        .text_color(if is_err {
                            crate::tone::text(cx.theme().danger, cx)
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(label),
                )
            })
            .children(receiver)
            .children(action_line)
            // Design `Composer / Default`: the generated shell (no empty slot
            // adds space since PEN-GEN-05), the staged file above the editor.
            .child({
                let slots = ramflux_desktop_navigation::generated::catalog::ComposerSlots::new(
                    "conversation".into(),
                    row,
                    div(),
                );
                let slots = match chip {
                    Some(chip) => slots.attachment(chip),
                    None => slots,
                };
                ramflux_desktop_navigation::generated::catalog::composer_shell(slots, palette)
            })
            .when_some(reason.filter(|_| enabled), |col, reason| {
                col.child(
                    div()
                        .id("composer-unavailable")
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(reason)
                        .test_support(),
                )
            })
    }
}

impl Composer {
    /// Focuses the text input.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Returns the active editable MLS group id when inline `@` mention
    /// autocomplete is permitted, else `None`.
    fn active_mls_group(&self, cx: &App) -> Option<String> {
        if self.sink.is_none()
            || self.draft.is_some()
            || self.mode != ComposerMode::Message
            || self.unavailable.message.is_some()
            || matches!(self.action, Some(MessageAction::Edit { .. }))
        {
            return None;
        }
        let group_id = ramflux_desktop_core::mls_group::group_of(self.context.as_ref()?)?;
        let store = self.store.read(cx).store();
        if store.mls_read_only(group_id).is_some() {
            return None;
        }
        Some(group_id.to_owned())
    }

    /// Active `@query` span at the current textarea cursor, if eligible and
    /// not dismissed by `Escape`.
    fn active_mention_span(&self, cx: &App) -> Option<(String, mention::MentionSpan)> {
        let group_id = self.active_mls_group(cx)?;
        let input = self.input.read(cx);
        let text = input.value();
        let cursor = input.cursor();
        let span = mention::active_mention_token(text.as_ref(), cursor)?;
        if self.mention.dismissed_at == Some(span.at_byte) {
            return None;
        }
        Some((group_id, span))
    }

    /// Filtered mention candidates for the currently active `@query` span, or
    /// empty when the popover should be hidden.
    pub fn active_mention_candidates(&self, cx: &App) -> Vec<mention::MentionCandidate> {
        let Some((group_id, span)) = self.active_mention_span(cx) else {
            return Vec::new();
        };
        mention::filter_candidates(self.store.read(cx).store(), &group_id, &span.query)
    }

    /// Whether the Telegram-style inline `@` autocomplete popover is visible.
    pub fn mention_popover_open(&self, cx: &App) -> bool {
        !self.active_mention_candidates(cx).is_empty()
    }

    /// Currently highlighted candidate index in the inline `@` popover.
    pub fn mention_selected_index(&self) -> usize {
        self.mention.selected_index
    }

    fn on_input_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(group_id) = self.active_mls_group(cx) {
            let text = self.input.read(cx).value().to_string();
            self.sync_recorded_mentions_for_text(&group_id, &text, cx);
        }
        self.sync_mention_token(window, cx);
    }

    fn sync_recorded_mentions_for_text(&self, group_id: &str, text: &str, cx: &App) {
        let store = self.store.read(cx).store();
        let current = store.mls_mentions(group_id);
        if current.is_empty() {
            return;
        }
        let kept = mention::prune_mentions_for_text(current.clone(), text);
        if kept != current {
            store.mls_set_mentions(group_id, kept);
        }
    }

    fn sync_mention_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group_id) = self.active_mls_group(cx) else {
            if self.mention.last_token.is_some() || self.mention.dismissed_at.is_some() {
                self.mention.last_token = None;
                self.mention.dismissed_at = None;
                self.mention.selected_index = 0;
                cx.notify();
            }
            return;
        };
        let (text, cursor) = {
            let input = self.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let span = mention::active_mention_token(&text, cursor);
        match span {
            None => {
                if self.mention.last_token.is_some() || self.mention.dismissed_at.is_some() {
                    self.mention.last_token = None;
                    self.mention.dismissed_at = None;
                    self.mention.selected_index = 0;
                    cx.notify();
                }
            }
            Some(span) => {
                if self.mention.dismissed_at.is_some_and(|at| at != span.at_byte) {
                    self.mention.dismissed_at = None;
                }
                let token_key = (span.at_byte, span.query.clone());
                if self.mention.last_token.as_ref() != Some(&token_key) {
                    self.mention.last_token = Some(token_key);
                    self.mention.selected_index = 0;
                    cx.notify();
                }
                // Ensure group members are loaded once when `@` triggers.
                let loaded = self
                    .store
                    .read(cx)
                    .store()
                    .mls_members(&group_id)
                    .is_some_and(|pages| pages.loaded);
                if !loaded
                    && self.mention.members_requested_for.as_deref() != Some(group_id.as_str())
                    && let Some(sink) = self.sink.clone()
                {
                    self.mention.members_requested_for = Some(group_id.clone());
                    sink.emit(
                        UiEventKind::MlsMembersRequested { group_id, cursor: None },
                        window,
                        cx,
                    );
                }
            }
        }
    }

    fn move_mention_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let candidates = self.active_mention_candidates(cx);
        let len = candidates.len();
        if len == 0 {
            return false;
        }
        let current = self.mention.selected_index.min(len - 1);
        self.mention.selected_index = if delta < 0 {
            if current == 0 { len - 1 } else { current - 1 }
        } else {
            (current + 1) % len
        };
        cx.notify();
        true
    }

    fn dismiss_active_mention(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((_, span)) = self.active_mention_span(cx) else {
            return false;
        };
        if self.active_mention_candidates(cx).is_empty() {
            return false;
        }
        self.mention.dismissed_at = Some(span.at_byte);
        self.mention.selected_index = 0;
        cx.notify();
        true
    }

    fn accept_active_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let candidates = self.active_mention_candidates(cx);
        if candidates.is_empty() {
            return false;
        }
        let idx = self.mention.selected_index.min(candidates.len() - 1);
        let chosen = candidates[idx].clone();
        self.select_mention(&chosen.anchor, &chosen.insert_name, window, cx);
        true
    }

    fn handle_mention_key(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.mention_popover_open(cx) {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        let plain =
            !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function;
        if !plain {
            return false;
        }
        match event.keystroke.key.as_str() {
            "up" if !modifiers.shift => self.move_mention_selection(-1, cx),
            "down" if !modifiers.shift => self.move_mention_selection(1, cx),
            "enter" | "tab" if !modifiers.shift => self.accept_active_mention(window, cx),
            "escape" => self.dismiss_active_mention(cx),
            _ => false,
        }
    }

    /// Inserts `@<insert_name> ` in place of the active `@query` span, records
    /// `(anchor, insert_name)` in the store's mentions for the group, keeps
    /// focus in the composer input, and dismisses the popover.
    pub fn select_mention(
        &mut self,
        anchor: &str,
        insert_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((group_id, span)) = self.active_mention_span(cx) else {
            return;
        };
        let text = self.input.read(cx).value().to_string();
        let (next_text, next_cursor) = mention::replace_mention_span(&text, &span, insert_name);
        self.store.read(cx).store().mls_add_mention(&group_id, anchor, insert_name);
        self.mention.selected_index = 0;
        self.mention.dismissed_at = None;
        self.mention.last_token = None;
        self.input.update(cx, |input, cx| {
            input.replace_all(next_text.clone(), window, cx);
            let pos = input.text().offset_to_position(next_cursor);
            input.set_cursor_position(pos, window, cx);
        });
        self.sync_recorded_mentions_for_text(&group_id, &next_text, cx);
        cx.notify();
    }

    /// Detects `@agent /new` (or `/new` with a selected AI mention) in an MLS
    /// group and enforces the admin or hosted-agent-owner gate before opening
    /// the single-tap confirmation dialog.
    fn intercept_mls_agent_reset(
        &self,
        group_id: &str,
        text: &str,
        cx: &App,
    ) -> Option<Result<(String, Option<String>), SharedString>> {
        let store = self.store.read(cx).store();
        let members: Vec<_> = store
            .mls_members(group_id)
            .map(|p| {
                p.rows
                    .values()
                    .filter(|m| m.ai_flag || store.mls_is_ai(group_id, &m.anchor))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if members.is_empty() {
            return None;
        }
        let matched = match_mls_reset_target(&members, &store.mls_mentions(group_id), text)?;
        let admin = store.mls_is_admin(group_id);
        let is_owner = store.agents().any(|a| a.agent_anchor == matched.anchor);
        if admin || is_owner {
            Some(Ok((matched.anchor.clone(), matched.display.clone())))
        } else {
            Some(Err(tr("group.agent.reset_denied")))
        }
    }
}

/// Parses `@<agent> /new` (or `/new` with a selected AI mention) against the
/// group's AI members.
fn match_mls_reset_target<'a>(
    ai_members: &'a [ramflux_desktop_core::mls_group::MemberRow],
    selected_mentions: &[(String, String)],
    text: &str,
) -> Option<&'a ramflux_desktop_core::mls_group::MemberRow> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("/new") {
        return selected_mentions
            .iter()
            .find_map(|(anchor, _)| ai_members.iter().find(|member| member.anchor == *anchor));
    }
    let after_at = trimmed.strip_prefix('@')?;
    let lower = after_at.to_ascii_lowercase();
    let prefix = lower.strip_suffix("/new")?;
    if !prefix.ends_with(char::is_whitespace) {
        return None;
    }
    let mention = after_at[..prefix.len()].trim();
    if mention.is_empty() {
        return None;
    }
    ai_members.iter().find(|member| {
        member.display.as_deref().is_some_and(|d| d.trim().eq_ignore_ascii_case(mention))
            || member.anchor.eq_ignore_ascii_case(mention)
    })
}

#[cfg(test)]
mod reset_gate_tests {
    use super::*;
    use ramflux_desktop_core::mls_group::{MemberRow, MlsRole};

    fn ai(anchor: &str, display: &str) -> MemberRow {
        MemberRow {
            anchor: anchor.to_owned(),
            display: Some(display.to_owned()),
            role: MlsRole::Member,
            ai_flag: true,
            devices: 1,
            is_me: false,
        }
    }

    #[test]
    fn matches_at_agent_slash_new_and_selected_mention() {
        let members = vec![ai("anchor-orbit", "Orbit"), ai("anchor-nova", "Nova Helper")];
        assert_eq!(
            match_mls_reset_target(&members, &[], "@Orbit /new").map(|m| m.anchor.as_str()),
            Some("anchor-orbit")
        );
        assert_eq!(
            match_mls_reset_target(&members, &[], "@nova helper /NEW").map(|m| m.anchor.as_str()),
            Some("anchor-nova")
        );
        assert!(match_mls_reset_target(&members, &[], "@Orbit hello /new").is_none());
        assert!(match_mls_reset_target(&members, &[], "/new").is_none());
        let mentions = vec![("anchor-orbit".to_owned(), "Orbit".to_owned())];
        assert_eq!(
            match_mls_reset_target(&members, &mentions, "/new").map(|m| m.anchor.as_str()),
            Some("anchor-orbit")
        );
    }
}
