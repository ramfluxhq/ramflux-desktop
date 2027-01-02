// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A new direct conversation with a contact, before its first message.
//!
//! Opening a draft (from a contact row, the command palette or the context
//! stack's "+") chooses the conversation's id once (a fresh random id from
//! the SDK, never derived from either identity), so a retry after a failure
//! names the same conversation. The composer then submits the first message
//! as [`UiEventKind::StartConversationRequested`]; the root turns it into
//! the `StartConversation` intent. The draft follows the outcome in the
//! store: the conversation appearing ends it ([`NewConversationEvent::Started`]),
//! a failed start shows the reason in place and keeps the typed text.
//!
//! Before anything is typed the draft runs the policy's own check
//! (`check_start_conversation`) and says why a conversation cannot start
//! yet, and what to do (accept the contact). A contact whose identity
//! change is not accepted is not refused here: the send is, by the SDK,
//! and the composer then asks the user to review the change. The draft
//! is view-local; nothing in it reaches the store.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, EventEmitter, IntoElement, Render, Role, SharedString, Subscription, Window,
    div,
};
use ramflux_desktop_core::{
    ContactLink, ContextId, IntentError, ParticipantId, Scope, Store, UiEventKind,
    check_start_conversation, methods,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};

/// Scope name of the draft's sink.
pub const SCOPE: &str = "new_conversation";

/// Where the draft is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the first message.
    Composing,
    /// The first message was submitted; `since` is the store's failure
    /// count at that time.
    Sending {
        /// Failures recorded before the submission.
        since: u64,
    },
    /// The start failed (translated reason).
    Failed(SharedString),
}

/// An open draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The contact.
    pub participant: ParticipantId,
    /// The id the conversation gets.
    pub context_id: ContextId,
    /// Progress.
    pub phase: Phase,
}

/// Reported to the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewConversationEvent {
    /// The conversation exists now; show it.
    Started(ContextId),
}

/// The draft view and its view-local state.
pub struct NewConversation {
    store: Entity<StoreHandle>,
    draft: Option<Draft>,
    /// Why no id could be chosen (no randomness), if so.
    id_error: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<NewConversationEvent> for NewConversation {}

impl NewConversation {
    /// No draft, following `store`.
    pub fn new(store: Entity<StoreHandle>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            if matches!(event, StoreEvent::Changed(_)) {
                this.observe(cx);
            }
        });
        Self { store, draft: None, id_error: None, _subscription: subscription }
    }

    /// Opens a draft with `participant` under a fresh conversation id.
    pub fn open(&mut self, participant: ParticipantId, cx: &mut Context<Self>) {
        match ramflux_desktop_sdk::fresh_conversation_id() {
            Ok(context_id) => {
                self.id_error = None;
                self.draft = Some(Draft { participant, context_id, phase: Phase::Composing });
            }
            Err(error) => {
                self.id_error = Some(SharedString::from(error));
                self.draft = None;
            }
        }
        cx.notify();
    }

    /// Closes the draft.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.draft.take().is_some() || self.id_error.take().is_some() {
            cx.notify();
        }
    }

    /// The open draft.
    pub fn draft(&self) -> Option<&Draft> {
        self.draft.as_ref()
    }

    /// Whether a draft (or its id failure) is shown.
    pub fn is_open(&self) -> bool {
        self.draft.is_some() || self.id_error.is_some()
    }

    /// Why the composer cannot submit now, if it cannot: the conversation
    /// cannot be started with this contact, or the first message is on
    /// its way.
    pub fn blocked(&self, store: &Store) -> Option<SharedString> {
        if let Some(error) = &self.id_error {
            return Some(error.clone());
        }
        let draft = self.draft.as_ref()?;
        if matches!(draft.phase, Phase::Sending { .. }) {
            return Some(tr("conversation.new.sending"));
        }
        if let Some(reason) = i18n::unsupported(store, methods::CONVERSATION_START) {
            return Some(reason);
        }
        if let Err(error) = check_start_conversation(store, &draft.participant) {
            return Some(refusal(store, &draft.participant, &error));
        }
        None
    }

    /// The sink the composer emits the first message through: scoped to
    /// the draft, which notes the submission and passes it on unchanged.
    pub fn sink(this: &Entity<Self>, root: &EventSink) -> EventSink {
        let weak = this.downgrade();
        root.scoped_map(Scope::Panel(SCOPE.to_owned()), move |event, _, cx| {
            if matches!(
                event.kind,
                UiEventKind::StartConversationRequested { .. } | UiEventKind::SendVoiceNote { .. }
            ) {
                weak.update(cx, |draft, cx| draft.submitted(cx)).ok();
            }
            Some(event)
        })
    }

    fn submitted(&mut self, cx: &mut Context<Self>) {
        let since = self.store.read(cx).store().failures_total();
        if let Some(draft) = &mut self.draft {
            draft.phase = Phase::Sending { since };
            cx.notify();
        }
    }

    /// Follows the store: the conversation appeared, or its start failed.
    fn observe(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone() else { return };
        let store = self.store.read(cx).store();
        let started_id = store.context(&draft.context_id).map(|c| c.id.clone()).or_else(|| {
            ramflux_desktop_core::selectors::contexts_with(store, &draft.participant)
                .into_iter()
                .find(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
                .map(|c| c.id.clone())
        });
        if let Some(started_id) = started_id {
            self.draft = None;
            cx.emit(NewConversationEvent::Started(started_id));
            cx.notify();
            return;
        }
        let Phase::Sending { since } = draft.phase else {
            // A refusal reason may have changed (the contact accepted).
            cx.notify();
            return;
        };
        if let Some(failure) = store.failures_since(since).iter().rev().find(|f| {
            matches!(f.method.as_str(), methods::CONVERSATION_START | methods::ATTACH_OBJECT)
        }) {
            let reason = i18n::backend_text(&failure.message);
            if let Some(draft) = &mut self.draft {
                draft.phase = Phase::Failed(reason);
            }
            cx.notify();
        }
    }
}

/// The contact's name as shown.
fn name(store: &Store, participant: &ParticipantId) -> String {
    store.participant(participant).map_or_else(|| participant.short(), |p| p.display.clone())
}

/// Why the policy refuses, with what to do about it.
fn refusal(store: &Store, participant: &ParticipantId, error: &IntentError) -> SharedString {
    let name = name(store, participant);
    let key = match error {
        IntentError::SelfParticipant(_) => "conversation.new.error.self",
        IntentError::ContactLinkState { link: ContactLink::Outgoing, .. } => {
            "conversation.new.error.not_accepted"
        }
        IntentError::ContactLinkState { link: ContactLink::Incoming, .. } => {
            "conversation.new.error.incoming"
        }
        IntentError::ContactLinkState { link: ContactLink::Blocked, .. } => {
            "conversation.new.error.blocked"
        }
        IntentError::ContactLinkState { .. } | IntentError::UnknownParticipant(_) => {
            "conversation.new.error.not_a_contact"
        }
        IntentError::NotReachable(_) => "conversation.new.error.unreachable",
        other => return SharedString::from(other.to_string()),
    };
    tr_args(key, &[("name", &name)])
}

impl Render for NewConversation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx).store();
        let palette = ramflux_desktop_navigation::palette(cx);
        let (muted, danger, border) = (palette.secondary, palette.danger, palette.line);
        let title = self.draft.as_ref().map_or_else(
            || tr("conversation.new.title_unknown"),
            |d| tr_args("conversation.new.title", &[("name", &name(store, &d.participant))]),
        );
        let identity = self
            .draft
            .as_ref()
            .and_then(|d| store.participant(&d.participant))
            .filter(|p| p.identity.is_changed());
        let blocked = self.blocked(store);
        let (status, failed) = match self.draft.as_ref().map(|d| &d.phase) {
            Some(Phase::Failed(reason)) => {
                (Some(tr_args("conversation.new.failed", &[("reason", reason)])), true)
            }
            Some(Phase::Sending { .. }) => (Some(tr("conversation.new.sending")), false),
            _ => (blocked.clone(), blocked.is_some()),
        };
        v_flex()
            .id("new-conversation")
            .test_support()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .id("new-conversation-header")
                    .gap(space(2.))
                    .px(space(4.))
                    .py(space(3.))
                    .border_b_1()
                    .border_color(border)
                    .child(Icon::new(IconName::User).small())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(title),
                    )
                    .children(identity.map(|p| {
                        div()
                            .text_size(text_caption())
                            .text_color(muted)
                            .child(i18n::identity_state(p.identity))
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(space(2.))
                    .px(space(6.))
                    .child(
                        div()
                            .text_size(text_secondary())
                            .text_color(muted)
                            .text_center()
                            .child(tr("conversation.new.hint")),
                    )
                    .children(status.map(|text| {
                        div()
                            .id("new-conversation-status")
                            .role(Role::Status)
                            .aria_label(text.clone())
                            .test_support()
                            .text_size(text_secondary())
                            .text_center()
                            .text_color(if failed { danger } else { muted })
                            .child(text)
                    })),
            )
    }
}
