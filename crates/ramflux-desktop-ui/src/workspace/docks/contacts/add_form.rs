// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The add-contact form: one field for what the contact shared (their
//! contact card, a link to it, or their principal id), an Add button, an
//! Import card file… button, and two lines under the field: what the typed
//! text is and how far it is trusted, then what happened.
//!
//! The form tells a card from an id with the core's own rule
//! (`classify_contact_input`) and checks either with the policy's check
//! (`check_add_contact_card`, `check_add_contact`) before emitting, so a
//! refusal is explained next to the field. A card is checked by the daemon
//! against its signature and pins the identity it names; an id is looked
//! up on the contact's node, and its root stays provisional until a card pins
//! it, which the line under the field says before anything is sent.
//!
//! Once submitted the form waits for the outcome without clearing the
//! field: the contact appearing in the list (for a card, any contact the
//! answer names) clears it; a failed add is shown under the field with the
//! daemon's reason. Editing the field forgets a pending submission. A card
//! file is read here (at most [`MAX_CONTACT_CARD_LEN`] bytes of text) and
//! submitted as it is.
//!
//! A card naming another identity than an earlier lookup by id found is not
//! applied by the daemon until the user confirms: the line under the field
//! then shows both roots with Replace and Keep. Replace sends the same card
//! again naming the looked-up root it replaces; Keep drops the card. Cards
//! need the account's home node: without one, the form says so and sends
//! nothing.
//!
//! A typed `@name` is looked up first: the form shows what the directory found
//! (the name, with the display name and bio the account published) or why it
//! could not answer, and the same button then reads "Send contact request" and
//! adds that account by username. A lookup is only shown while the field still
//! holds the name looked up; editing the field forgets it.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Entity, Role, SharedString, Window, div};
use ramflux_desktop_core::{
    AccountId, ContactCardProblem, ContactIdProblem, ContactInput, ContactLink, IntentError,
    MAX_CONTACT_CARD_LEN, ParticipantId, Store, UsernameLookup, check_add_contact,
    check_add_contact_card, classify_contact_input, methods, selectors,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption};

use crate::app::ChangeSet;
use crate::i18n::{self, tr, tr_args};

/// What the line under the field says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormNote {
    /// Waiting for the daemon's answer about this id.
    Adding(ParticipantId),
    /// Waiting for the daemon's answer about a contact card.
    AddingCard,
    /// Waiting for the daemon's answer about an unsolicited open-account message.
    SendingOpenMessage,
    /// The id or card was refused before or by the daemon.
    Error(SharedString),
    /// The card names another identity than the provisional (looked-up)
    /// one: the translated explanation with both roots, waiting for
    /// Replace or Keep.
    ConfirmRoot(SharedString),
}

/// The daemon's key for a root replacement to confirm (written by the SDK
/// translator with `name`, `previous` and `proposed`).
const ROOT_REPLACEMENT: &str = "backend.contact.root_replacement";

/// The looked-up root a root replacement message names, if it is one.
fn replaced_root(message: &str) -> Option<String> {
    let (key, args) = message.split_once(' ')?;
    if key != ROOT_REPLACEMENT {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(args).ok()?;
    args["previous"].as_str().filter(|r| !r.is_empty()).map(str::to_owned)
}

/// What the form emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// Add by principal id.
    Id(ParticipantId),
    /// Look a typed `@name` up in the username directory, before adding it.
    Resolve(String),
    /// Add by the username they claimed (typed with a leading `@`), once
    /// its lookup found the account.
    Username(String),
    /// Add from a contact card.
    Card(String),
    /// Add from a contact card that replaces the provisional root the user
    /// compared and confirmed.
    CardReplacing {
        /// The card.
        card: String,
        /// The looked-up root it replaces.
        previous_root: String,
    },
}

/// A submission waiting for its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// By id; done when that participant is a contact.
    Id(ParticipantId, u64),
    /// By card (typed, or from a file); done when the answer names a
    /// contact.
    Card { since: u64, from_file: bool, card: String },
    /// By username; done when the answer names a contact.
    Username(u64),
    /// Unsolicited open-account message; done when `conversation.start.open` succeeds.
    OpenMessage(u64),
}

/// View-local state of the form.
pub struct AddForm {
    input: Entity<InputState>,
    open_input: Entity<InputState>,
    note: Option<FormNote>,
    /// The last card was added (shown until the field is edited).
    card_added: bool,
    pending: Option<Pending>,
    /// The field value the note belongs to; editing it clears the note.
    noted_value: String,
    /// The open-message field value the note belongs to; editing it clears the note.
    noted_open_value: String,
    /// A card waiting for the user to confirm it replaces a looked-up root:
    /// the card and that root.
    confirming: Option<(String, String, bool)>,
    /// The `@name` last looked up by this form (its answer is shown while
    /// the field still holds it).
    resolving: Option<String>,
}

/// Whether `id` names an established or requested contact in `store`.
fn is_contact(store: &Store, id: &ParticipantId) -> bool {
    store
        .participant(id)
        .is_some_and(|p| matches!(p.link_state(), ContactLink::Accepted | ContactLink::Outgoing))
}

/// Whether adding `id` asks again after this account's request to them
/// ended unaccepted (declined or expired): the add is done once a new
/// request waits, and a refusal (a decline cooling down) is shown.
fn asking_again(store: &Store, id: &ParticipantId) -> bool {
    selectors::outgoing_contact_request(store, id).is_some_and(|r| !r.state.is_pending())
}

impl AddForm {
    /// A form with an empty field.
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let input =
            i18n::localized_input("dock.contacts.add.placeholder", window, cx, |input| input);
        let open_input =
            i18n::localized_input("dock.contacts.add.open_placeholder", window, cx, |input| input);
        Self {
            input,
            open_input,
            note: None,
            card_added: false,
            pending: None,
            noted_value: String::new(),
            noted_open_value: String::new(),
            confirming: None,
            resolving: None,
        }
    }

    /// The field.
    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    /// The inline open-message field (shown when a looked-up `@name` accepts
    /// messages from anyone).
    pub fn open_input(&self) -> &Entity<InputState> {
        &self.open_input
    }

    /// Takes the target username and message text when the looked-up account
    /// has open messaging enabled and the inline message field is non-empty.
    pub fn take_open_message(
        &mut self,
        store: &Store,
        account: Option<&AccountId>,
        cx: &App,
    ) -> Option<(String, String)> {
        if self.pending.is_some() {
            return None;
        }
        let name = match self.shown_lookup(store, account)? {
            UsernameLookup::Found { name, reach_open: true, .. } => name.clone(),
            _ => return None,
        };
        let value = self.input.read(cx).value().trim().to_owned();
        let text = self.open_input.read(cx).value().trim().to_owned();
        self.noted_value = value;
        self.noted_open_value.clone_from(&text);
        if text.is_empty() {
            self.note = Some(FormNote::Error(tr("dock.contacts.add.error.open_empty")));
            return None;
        }
        self.pending = Some(Pending::OpenMessage(store.failures_total()));
        self.note = Some(FormNote::SendingOpenMessage);
        Some((name, text))
    }

    /// The line under the field.
    pub fn note(&self) -> Option<&FormNote> {
        self.note.as_ref()
    }

    /// Whether the last card was added and nothing else is said.
    pub fn card_added(&self) -> bool {
        self.card_added && self.note.is_none()
    }

    /// Moves keyboard focus to the field.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Checks the typed text. Returns what to emit, or `None` with the
    /// reason shown under the field.
    pub fn take_submission(
        &mut self,
        store: &Store,
        account: Option<&AccountId>,
        cx: &App,
    ) -> Option<Submission> {
        let value = self.input.read(cx).value().trim().to_owned();
        self.noted_value.clone_from(&value);
        self.submit(store, account, &value)
    }

    /// Checks card text read from a file and submits it; the field keeps
    /// what was typed.
    pub fn take_card_file(&mut self, store: &Store, text: &str, cx: &App) -> Option<Submission> {
        if self.pending.is_some() {
            return None;
        }
        self.noted_value = self.input.read(cx).value().trim().to_owned();
        self.confirming = None;
        if super::without_home_node(store) {
            self.note = Some(FormNote::Error(tr("backend.contact.no_home_node")));
            return None;
        }
        match check_add_contact_card(text) {
            Ok(card) => {
                self.pending = Some(Pending::Card {
                    since: store.failures_total(),
                    from_file: true,
                    card: card.to_owned(),
                });
                self.note = Some(FormNote::AddingCard);
                Some(Submission::Card(card.to_owned()))
            }
            Err(error) => {
                self.note = Some(FormNote::Error(refusal(&error)));
                None
            }
        }
    }

    /// Shows why a card file could not be read.
    pub fn file_failed(&mut self, reason: SharedString) {
        self.note = Some(FormNote::Error(reason));
    }

    fn submit(
        &mut self,
        store: &Store,
        account: Option<&AccountId>,
        value: &str,
    ) -> Option<Submission> {
        if self.pending.is_some() {
            return None;
        }
        self.confirming = None;
        // `@name`: looked up first (the daemon refuses when no directory is
        // provisioned, and says why). Once the lookup found the account, the
        // same submission sends the contact request.
        if let Some(name) = value.strip_prefix('@') {
            let name = name.trim();
            if name.is_empty() || name.chars().any(char::is_whitespace) {
                self.note = Some(FormNote::Error(tr("dock.contacts.add.bad_username")));
                return None;
            }
            if self.found_name(store, account).is_some_and(|found| found.eq_ignore_ascii_case(name))
            {
                self.note = Some(FormNote::AddingCard);
                self.pending = Some(Pending::Username(store.failures_total()));
                return Some(Submission::Username(name.to_owned()));
            }
            self.note = None;
            self.pending = None;
            self.resolving = Some(name.to_owned());
            return Some(Submission::Resolve(name.to_owned()));
        }
        if matches!(classify_contact_input(value), ContactInput::Card(_))
            && super::without_home_node(store)
        {
            self.note = Some(FormNote::Error(tr("backend.contact.no_home_node")));
            return None;
        }
        let checked = match classify_contact_input(value) {
            ContactInput::Card(card) => check_add_contact_card(card).map(|card| {
                let pending = Pending::Card {
                    since: store.failures_total(),
                    from_file: false,
                    card: card.to_owned(),
                };
                (pending, Submission::Card(card.into()))
            }),
            ContactInput::PrincipalId(id) => check_add_contact(store, id)
                .map(|id| (Pending::Id(id.clone(), store.failures_total()), Submission::Id(id))),
        };
        match checked {
            Ok((pending, submission)) => {
                self.note = Some(match &submission {
                    Submission::Id(id) => FormNote::Adding(id.clone()),
                    Submission::Card(_)
                    | Submission::CardReplacing { .. }
                    | Submission::Username(_)
                    | Submission::Resolve(_) => FormNote::AddingCard,
                });
                self.pending = Some(pending);
                Some(submission)
            }
            Err(error) => {
                self.note = Some(FormNote::Error(refusal(&error)));
                None
            }
        }
    }

    /// Replace pressed on a root to confirm: the same card again, naming
    /// the looked-up root it replaces.
    pub fn confirm_root(&mut self, store: &Store) -> Option<Submission> {
        let (card, previous_root, from_file) = self.confirming.take()?;
        self.pending =
            Some(Pending::Card { since: store.failures_total(), from_file, card: card.clone() });
        self.note = Some(FormNote::AddingCard);
        Some(Submission::CardReplacing { card, previous_root })
    }

    /// Keep pressed on a root to confirm: the card is dropped and the
    /// contact keeps the identity it has.
    pub fn keep_root(&mut self) {
        self.confirming = None;
        self.note = None;
    }

    /// Whether a root replacement waits for the user.
    pub fn is_confirming(&self) -> bool {
        self.confirming.is_some()
    }

    /// Follows the store after a submission: the contact appeared (clear the
    /// field) or the add failed (show why). Returns whether the field must
    /// be cleared.
    pub fn observe(&mut self, store: &Store, changes: Option<&ChangeSet>, cx: &App) -> bool {
        let value = self.input.read(cx).value().trim().to_owned();
        let open_value = self.open_input.read(cx).value().trim().to_owned();
        if value != self.noted_value {
            // The user edited the field: what was said no longer applies.
            self.note = None;
            self.card_added = false;
            self.pending = None;
            self.confirming = None;
            self.resolving = None;
            self.noted_value = value;
            self.noted_open_value = open_value;
            return false;
        }
        if open_value != self.noted_open_value {
            // The user edited the open-message field: forget any open-message
            // error or pending send while keeping the resolved `@username`.
            if !matches!(self.note, Some(FormNote::ConfirmRoot(_))) {
                self.note = None;
            }
            if matches!(self.pending, Some(Pending::OpenMessage(_))) {
                self.pending = None;
            }
            self.noted_open_value = open_value;
            return false;
        }
        let (added, since, method, typed) = match self.pending.clone() {
            None => return false,
            Some(Pending::Id(id, since)) => (
                is_contact(store, &id) && !asking_again(store, &id),
                since,
                methods::CONTACT_ADD,
                true,
            ),
            Some(Pending::Card { since, from_file, .. }) => {
                let named = changes
                    .is_some_and(|changes| changes.participants().any(|id| is_contact(store, id)));
                (named, since, methods::CONTACT_CARD_IMPORT, !from_file)
            }
            Some(Pending::Username(since)) => {
                let named = changes
                    .is_some_and(|changes| changes.participants().any(|id| is_contact(store, id)));
                (named, since, methods::USERNAME_CONTACT_ADD, true)
            }
            Some(Pending::OpenMessage(since)) => {
                let sent = changes.is_some_and(|changes| {
                    changes.domain().succeeded_methods.contains(methods::CONVERSATION_OPEN_START)
                });
                (sent, since, methods::CONVERSATION_OPEN_START, true)
            }
        };
        if added {
            // A card's add is confirmed also when it named a contact that was
            // already known (a re-add), where nothing else on screen changes.
            self.card_added = matches!(self.pending, Some(Pending::Card { .. }));
            let was_open = matches!(self.pending, Some(Pending::OpenMessage(_)));
            self.pending = None;
            self.note = None;
            if typed {
                self.noted_value.clear();
                self.noted_open_value.clear();
            }
            if was_open {
                self.resolving = None;
            }
            return typed;
        }
        if let Some(failure) = store.failures_since(since).iter().rev().find(|f| f.method == method)
        {
            let pending = self.pending.take();
            if let (Some(previous), Some(Pending::Card { card, from_file, .. })) =
                (replaced_root(&failure.message), pending)
            {
                // Nothing was replaced: both roots are shown to compare.
                self.confirming = Some((card, previous, from_file));
                self.note = Some(FormNote::ConfirmRoot(i18n::backend_text(&failure.message)));
                return false;
            }
            let key = if method == methods::CONVERSATION_OPEN_START {
                "dock.contacts.add.open_failed"
            } else {
                "dock.contacts.add.failed"
            };
            self.note = Some(FormNote::Error(tr_args(
                key,
                &[("reason", &i18n::backend_text(&failure.message))],
            )));
        }
        false
    }

    /// Whether a submission waits for its outcome.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The name the last lookup of this form found an account for, while
    /// the store still holds that answer.
    fn found_name<'a>(&self, store: &'a Store, account: Option<&AccountId>) -> Option<&'a str> {
        let resolving = self.resolving.as_deref()?;
        match store.username_lookup(account)? {
            UsernameLookup::Found { name, .. } if name.eq_ignore_ascii_case(resolving) => {
                Some(name.as_str())
            }
            _ => None,
        }
    }

    /// The lookup answer this form shows for the name it looked up.
    pub fn shown_lookup<'a>(
        &self,
        store: &'a Store,
        account: Option<&AccountId>,
    ) -> Option<&'a UsernameLookup> {
        let resolving = self.resolving.as_deref()?;
        store.username_lookup(account).filter(|lookup| match lookup {
            UsernameLookup::Found { name, .. }
            | UsernameLookup::NotFound { name }
            | UsernameLookup::Refused { name, .. } => name.eq_ignore_ascii_case(resolving),
        })
    }

    /// What the field holds now and how far it will be trusted, for the
    /// line under it.
    fn kind_hint(&self, cx: &App) -> SharedString {
        let value = self.input.read(cx).value().trim().to_owned();
        if value.is_empty() {
            return tr("dock.contacts.add.help");
        }
        if value.starts_with('@') {
            return tr("dock.contacts.add.kind_username");
        }
        match classify_contact_input(&value) {
            ContactInput::Card(_) => tr("dock.contacts.add.kind_card"),
            ContactInput::PrincipalId(_) => tr("dock.contacts.add.kind_id"),
        }
    }
}

/// Reads a contact card file: at most [`MAX_CONTACT_CARD_LEN`] bytes of
/// UTF-8 text.
///
/// # Errors
///
/// The translated reason.
pub fn read_card_file(path: &std::path::Path) -> Result<String, SharedString> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)
        .map_err(|e| tr_args("dock.contacts.add.file_unreadable", &[("reason", &e.to_string())]))?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(MAX_CONTACT_CARD_LEN).unwrap_or(u64::MAX).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| tr_args("dock.contacts.add.file_unreadable", &[("reason", &e.to_string())]))?;
    if bytes.len() > MAX_CONTACT_CARD_LEN {
        return Err(tr("dock.contacts.add.error.card_too_long"));
    }
    String::from_utf8(bytes).map_err(|_| tr("dock.contacts.add.file_not_text"))
}

/// Why the policy refuses the id or card, for the line under the field.
fn refusal(error: &IntentError) -> SharedString {
    match error {
        IntentError::InvalidContactId(ContactIdProblem::Empty)
        | IntentError::InvalidContactCard(ContactCardProblem::Empty) => {
            tr("dock.contacts.add.error.empty")
        }
        IntentError::InvalidContactId(ContactIdProblem::Spaces) => {
            tr("dock.contacts.add.error.spaces")
        }
        IntentError::InvalidContactId(ContactIdProblem::TooLong) => {
            tr("dock.contacts.add.error.too_long")
        }
        IntentError::InvalidContactCard(ContactCardProblem::TooLong) => {
            tr("dock.contacts.add.error.card_too_long")
        }
        IntentError::InvalidContactCard(ContactCardProblem::Control) => {
            tr("dock.contacts.add.error.card_control")
        }
        IntentError::ContactLinkState { link: ContactLink::Blocked, .. } => {
            tr("dock.contacts.add.error.blocked")
        }
        IntentError::ContactLinkState { link: ContactLink::Incoming, .. } => {
            tr("dock.contacts.add.error.incoming")
        }
        IntentError::ContactLinkState { .. } => tr("dock.contacts.add.error.exists"),
        other => SharedString::from(other.to_string()),
    }
}

/// The form's controls, wired by the dock.
pub struct Controls<A, I> {
    /// Why adding is unavailable, if it is.
    pub disabled: Option<SharedString>,
    /// Why adding a card is unavailable (no home node), if it is.
    pub card_disabled: Option<SharedString>,
    /// Add pressed.
    pub on_add: A,
    /// Import card file… pressed.
    pub on_import: I,
    /// Replace and Keep pressed on a root to confirm.
    pub on_root: RootHandlers,
    /// Send unsolicited open message pressed (when `lookup` has `reach_open: true`).
    pub on_open_send: super::rows::Click,
    /// The answer to the typed `@name` lookup, when this form shows one.
    pub lookup: Option<UsernameLookup>,
}

/// Handlers of a root replacement's Replace and Keep.
pub struct RootHandlers {
    /// Replace pressed.
    pub replace: super::rows::Click,
    /// Keep pressed.
    pub keep: super::rows::Click,
}

/// The form: field and Add button, the trust line, the note line, and the
/// card file import.
pub fn render<A, I>(form: &AddForm, controls: Controls<A, I>, cx: &App) -> AnyElement
where
    A: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    I: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
{
    build(form, controls, cx, false).0
}

/// The form for the add-contact dialog (board F02): the labelled field
/// full width with its lines under it, and the Add button apart, for the
/// dialog's button row.
pub fn render_dialog<A, I>(
    form: &AddForm,
    controls: Controls<A, I>,
    cx: &App,
) -> (AnyElement, AnyElement)
where
    A: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    I: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
{
    let (body, button) = build(form, controls, cx, true);
    (body, button.unwrap_or_else(|| div().into_any_element()))
}

fn build<A, I>(
    form: &AddForm,
    controls: Controls<A, I>,
    cx: &App,
    dialog: bool,
) -> (AnyElement, Option<AnyElement>)
where
    A: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    I: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
{
    let Controls { disabled, card_disabled, on_add, on_import, on_root, on_open_send, lookup } =
        controls;
    let found = matches!(lookup, Some(UsernameLookup::Found { .. }));
    let reach_open = matches!(lookup, Some(UsernameLookup::Found { reach_open: true, .. }));
    let button = Button::new("contact-add")
        .when(!dialog, |button| button.small().icon(IconName::Plus))
        .when(dialog, |button| button.design_primary(cx))
        .when(!dialog, |button| button.design_secondary(cx))
        .design_label(tr(match (found, dialog) {
            (true, _) => "dock.contacts.add.send_request",
            (false, true) => "dock.contacts.add.submit_dialog",
            (false, false) => "dock.contacts.add.submit",
        }))
        .design_disabled(form.is_pending(), cx)
        .on_click(on_add);
    let import = Button::new("contact-import")
        .xsmall()
        .ghost()
        .icon(IconName::FolderOpen)
        .label(tr("dock.contacts.add.import"))
        .disabled(form.is_pending())
        .on_click(on_import);
    let note = form.note().map(|note| {
        let (text, color) = match note {
            FormNote::Adding(id) => (
                tr_args("dock.contacts.add.adding", &[("id", id.as_str())]),
                cx.theme().muted_foreground,
            ),
            FormNote::AddingCard => {
                (tr("dock.contacts.add.adding_card"), cx.theme().muted_foreground)
            }
            FormNote::SendingOpenMessage => {
                (tr("dock.contacts.add.sending_open"), cx.theme().muted_foreground)
            }
            FormNote::Error(text) => (text.clone(), cx.theme().danger),
            FormNote::ConfirmRoot(text) => (text.clone(), cx.theme().warning),
        };
        div()
            .id("contact-add-note")
            .role(Role::Status)
            .aria_label(text.clone())
            .test_support()
            .text_size(text_caption())
            .text_color(color)
            .child(text)
    });
    let added = form.card_added().then(|| {
        let text = tr("dock.contacts.add.card_added");
        div()
            .id("contact-add-card-added")
            .role(Role::Status)
            .aria_label(text.clone())
            .test_support()
            .text_size(text_caption())
            .text_color(cx.theme().muted_foreground)
            .child(text)
    });
    let confirm = form.is_confirming().then(|| {
        let RootHandlers { replace, keep } = on_root;
        h_flex()
            .id("contact-root-confirm")
            .gap(space(2.))
            .child(
                Button::new("contact-root-replace")
                    .xsmall()
                    .design_secondary(cx)
                    .design_label(tr("dock.contacts.add.root_replace"))
                    .on_click(replace),
            )
            .child(
                Button::new("contact-root-keep")
                    .xsmall()
                    .ghost()
                    .label(tr("dock.contacts.add.root_keep"))
                    .on_click(keep),
            )
    });
    let hint = form.kind_hint(cx);
    let lookup_card = lookup.as_ref().map(|lookup| lookup_card(lookup, cx));
    let open_composer = reach_open.then(|| {
        let open_field = Input::new(form.open_input())
            .id("contact-add-open-message")
            .small()
            .aria_label(tr("dock.contacts.add.open_placeholder"));
        let send_btn = Button::new("contact-add-open-send")
            .small()
            .design_secondary(cx)
            .design_label(tr("dock.contacts.add.send_message"))
            .design_disabled(form.is_pending(), cx)
            .on_click(on_open_send);
        h_flex()
            .id("contact-add-open-row")
            .gap(space(2.))
            .child(open_field.flex_1())
            .child(send_btn)
    });
    let field =
        Input::new(form.input()).id("contact-add-id").aria_label(tr("dock.contacts.add.label"));
    let button = crate::gate::gated(button, disabled.clone(), cx);
    let import = h_flex().child(crate::gate::gated(import, disabled.or(card_disabled), cx));
    let kind = div()
        .id("contact-add-kind")
        .aria_label(hint.clone())
        .test_support()
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(hint);
    if dialog {
        let body = v_flex()
            .id("contact-add")
            .gap(space(2.))
            .child(
                div()
                    .text_size(ramflux_desktop_navigation::scale::text_secondary())
                    .font_medium()
                    .child(tr("dock.contacts.add.label")),
            )
            .child(field)
            .child(kind)
            .children(lookup_card)
            .children(open_composer)
            .children(note)
            .children(added)
            .children(confirm)
            .child(import)
            .into_any_element();
        return (body, Some(button.into_any_element()));
    }
    let body = v_flex()
        .id("contact-add")
        .gap(space(1.))
        .px(space(3.))
        .pb(space(2.))
        .child(h_flex().gap(space(2.)).child(field.small().flex_1()).child(button))
        .child(kind)
        .children(lookup_card)
        .children(open_composer)
        .children(note)
        .children(added)
        .children(confirm)
        .child(import)
        .into_any_element();
    (body, None)
}

/// What a `@name` lookup found, or why it could not answer, for the line
/// under the field.
fn lookup_card(lookup: &UsernameLookup, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let (title, details, color): (SharedString, Vec<SharedString>, _) = match lookup {
        UsernameLookup::Found { name, display_name, bio, .. } => {
            let title = tr_args("dock.contacts.add.found", &[("name", &format!("@{name}"))]);
            let details = [display_name, bio]
                .into_iter()
                .flatten()
                .map(|text| SharedString::from(text.clone()))
                .collect();
            (title, details, cx.theme().foreground)
        }
        UsernameLookup::NotFound { .. } => {
            (tr("username.error.not_found"), Vec::new(), cx.theme().warning)
        }
        UsernameLookup::Refused { code, retry_after_ms, .. } => {
            let title = i18n::username_refusal(code, *retry_after_ms);
            (title, Vec::new(), cx.theme().danger)
        }
    };
    v_flex()
        .id("contact-add-lookup")
        .gap(space(1.))
        .child(
            div()
                .id("contact-add-lookup-title")
                .role(Role::Status)
                .aria_label(title.clone())
                .test_support()
                .text_size(text_caption())
                .text_color(color)
                .child(title),
        )
        .children(details.into_iter().map(|detail| {
            div()
                .id("contact-add-lookup-detail")
                .aria_label(detail.clone())
                .test_support()
                .text_size(text_caption())
                .text_color(muted)
                .child(detail)
        }))
        .into_any_element()
}
