// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Operating-system notifications with preview privacy.
//!
//! A [`Notice`] says what happened (a message, an approval request, an
//! incoming call), in which conversation and from whom. [`compose`] decides,
//! from the device's [`PreviewLevel`], what the notification shows; the
//! [`Ledger`] decides when it may be shown and keeps every delivered
//! notification per account and conversation so it can be taken back; a
//! [`Notifier`] hands it to the platform. The decision and the bookkeeping
//! are platform-neutral and unit-tested; only delivery is per platform:
//!
//! - **Linux** ([`linux`]): the freedesktop notifications D-Bus interface
//!   over one session-bus connection owned by one long-lived task, with the
//!   `desktop-entry` hint (the app id, so the server finds the launcher
//!   entry and icon), the `transient` hint on every notification that
//!   carries a name or text (servers such as Omarchy's keep a history on
//!   disk; transient notifications are never written to it), urgency
//!   (critical for calls), replacement in place per conversation, and
//!   `CloseNotification` to take one back. Signals are accepted only from
//!   the current owner of the server's name ([`server`]).
//! - **macOS** ([`macos`]): `UNUserNotificationCenter`, only from the app
//!   bundle registered under the app's identifier and only once the user
//!   allowed notifications; a bare binary shows nothing. A notification is
//!   replaced in place through its request identifier and taken back by
//!   removing that identifier. A group message names the sender in the
//!   title and the group in the subtitle (a one-line title would cut the
//!   group off).
//! - **Elsewhere**: a no-op.
//!
//! What raises a notice is [`incoming`]: a message the daemon announced as
//! received, in a direct or group conversation, while the window is not the
//! active one, never for an account whose app lock is engaged or not known
//! yet. Calls are not raised yet.
//!
//! Taking back: when an account's app lock engages, when it signs out or is
//! removed, everything of that account goes; when a conversation is opened
//! or read, that conversation's goes; when the preview level is lowered,
//! everything goes; when the app quits, everything goes, and the quit waits
//! up to [`QUIT_WAIT`] for the platform to finish (see [`quit`]). Only a
//! crash leaves notifications behind (macOS removes them at the next start;
//! on Linux the server's own timeout applies).
//!
//! Limits, so a remote sender cannot grow banners or platform resources:
//! one live notification per conversation (replaced in place), at most one
//! new presentation per conversation every [`COOL_DOWN`] (later messages
//! wait and are shown as one, the newest), at most [`RATE_CAP`]
//! presentations in any [`RATE_WINDOW`] across all conversations, and at
//! most [`MAX_LIVE`] notifications kept (the oldest is taken back first).

pub mod incoming;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod server;

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc;
use std::task::Poll;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, BorrowAppContext as _, Entity,
    Global, Task,
};
use ramflux_desktop_core::source::SourceWake;
use ramflux_desktop_core::{AccountId, ContextId, Store};
use ramflux_desktop_sdk::local::{NotificationSettings, NotificationStore, PreviewLevel, app_log};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::i18n::{tr, tr_args};
use crate::shell::Shell;

/// The longest text preview shown, in grapheme clusters.
pub const PREVIEW_GRAPHEMES: usize = 160;

/// The longest sender or group name shown, in grapheme clusters.
pub const NAME_GRAPHEMES: usize = 48;

/// The shortest time between two presentations for one conversation.
pub const COOL_DOWN: Duration = Duration::from_secs(15);

/// The window of the global presentation cap.
pub const RATE_WINDOW: Duration = Duration::from_secs(60);

/// The most presentations (new or replacing) in any [`RATE_WINDOW`].
pub const RATE_CAP: usize = 8;

/// The most notifications kept at once (delivered or waiting).
pub const MAX_LIVE: usize = 24;

/// The longest the quit waits for the platform to take every notification
/// back. GPUI gives all quit handlers together 200 ms before it exits, so
/// this stays below that; shutdown is never blocked longer.
pub const QUIT_WAIT: Duration = Duration::from_millis(150);

/// What a notice is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoticeKind {
    /// A message arrived.
    #[default]
    Message,
    /// Someone (usually an agent) asks for an approval.
    Approval,
    /// An incoming call rings.
    Call,
}

impl NoticeKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Approval => "approval",
            Self::Call => "call",
        }
    }
}

/// Something worth telling the user about outside the window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notice {
    /// What happened.
    pub kind: NoticeKind,
    /// The conversation it belongs to (opened on click).
    pub conversation: Option<ContextId>,
    /// Who sent it (a display name, as the peer chose it).
    pub sender: Option<String>,
    /// Whether the sender is an agent (the banner carries the AI marker).
    pub agent: bool,
    /// The group's title, when the conversation is a group.
    pub group: Option<String>,
    /// The message text, or what the approval asks for.
    pub text: Option<String>,
}

/// How insistently the notification server should present it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// Ordinary.
    Normal,
    /// Needs attention now (stays until handled on most servers).
    Critical,
}

/// What a notification shows and how it behaves, decided by [`compose`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The first line (Linux summary): the title, then the group, if any.
    pub summary: String,
    /// The first line without the group (macOS title).
    pub title: String,
    /// The group's name, when the summary names it (macOS subtitle).
    pub subtitle: Option<String>,
    /// The rest (may be empty).
    pub body: String,
    /// Whether the server must not keep it in a history: set whenever the
    /// summary or body carries anything taken from the notice (a name or
    /// text).
    pub transient: bool,
    /// Urgency.
    pub urgency: Urgency,
    /// One live notification per key and account: a new one with the same
    /// key replaces the old one (per conversation and kind).
    pub replace_key: Option<String>,
    /// The conversation the click opens.
    pub conversation: Option<ContextId>,
    /// The label of the click action (some servers show it).
    pub open_label: String,
}

/// Characters that reorder or hide text around them: the bidirectional
/// embeddings, overrides, isolates and marks.
fn reorders(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// `text` without control characters (line breaks kept when `lines`) and
/// without bidirectional controls, trimmed and shortened to `cap` grapheme
/// clusters (an ellipsis marks a cut).
fn clean(text: &str, lines: bool, cap: usize) -> String {
    let kept: String = text
        .chars()
        .map(|c| if c == '\n' && !lines { ' ' } else { c })
        .filter(|c| (*c == '\n' || !c.is_control()) && !reorders(*c))
        .collect();
    let kept = kept.trim();
    let mut graphemes = kept.graphemes(true);
    let mut out: String = graphemes.by_ref().take(cap).collect();
    if graphemes.next().is_some() {
        out.push('\u{2026}');
    }
    out
}

/// A text preview: control and bidirectional characters removed (line
/// breaks kept), shortened to [`PREVIEW_GRAPHEMES`].
pub fn preview(text: &str) -> String {
    clean(text, true, PREVIEW_GRAPHEMES)
}

/// A sender or group name: one line, control and bidirectional characters
/// removed, shortened to [`NAME_GRAPHEMES`].
pub fn clean_name(name: &str) -> String {
    clean(name, false, NAME_GRAPHEMES)
}

fn nonempty(value: Option<&String>, clean_with: fn(&str) -> String) -> Option<String> {
    value.map(|v| clean_with(v)).filter(|v| !v.is_empty())
}

/// What `notice` shows at `level` (see [`PreviewLevel`]).
///
/// - [`PreviewLevel::SenderAndText`]: the sender and the text.
/// - [`PreviewLevel::SenderOnly`]: the sender and a generic line.
/// - [`PreviewLevel::Generic`]: a generic line only.
///
/// At the two levels that name the sender, an agent carries the AI marker
/// and a group message names the group. [`Shown::transient`] is set
/// whenever the result holds a name or the text.
pub fn compose(notice: &Notice, level: PreviewLevel) -> Shown {
    let sender = match level {
        PreviewLevel::Generic => None,
        _ => nonempty(notice.sender.as_ref(), clean_name),
    };
    let text = match level {
        PreviewLevel::SenderAndText => nonempty(notice.text.as_ref(), preview),
        _ => None,
    };
    let title = match notice.kind {
        NoticeKind::Message => tr("notify.message.title"),
        NoticeKind::Approval => tr("notify.approval.title"),
        NoticeKind::Call => tr("notify.call.title"),
    }
    .to_string();
    let named = sender.as_deref().map(|sender| {
        if notice.agent {
            tr_args("notify.sender.agent", &[("sender", sender)]).to_string()
        } else {
            sender.to_owned()
        }
    });
    let group = match (notice.kind, named.as_deref()) {
        (NoticeKind::Message, Some(_)) => nonempty(notice.group.as_ref(), clean_name),
        _ => None,
    };
    let headline = match (notice.kind, named.as_deref()) {
        (NoticeKind::Message, Some(sender)) => sender.to_owned(),
        (NoticeKind::Approval, Some(sender)) => {
            tr_args("notify.approval.from", &[("sender", sender)]).to_string()
        }
        (NoticeKind::Call, Some(sender)) => {
            tr_args("notify.call.from", &[("sender", sender)]).to_string()
        }
        (_, None) => title.clone(),
    };
    let summary = match &group {
        Some(group) => {
            tr_args("notify.sender.in_group", &[("sender", &headline), ("group", group)])
                .to_string()
        }
        None => headline.clone(),
    };
    let body = match (&text, notice.kind, &sender) {
        (Some(text), _, _) => text.clone(),
        // The sender is the summary: say what it is about underneath.
        (None, NoticeKind::Message, Some(_)) => title,
        (None, _, _) => String::new(),
    };
    Shown {
        summary,
        title: headline,
        subtitle: group,
        body,
        transient: sender.is_some() || text.is_some(),
        urgency: match notice.kind {
            NoticeKind::Call => Urgency::Critical,
            NoticeKind::Message | NoticeKind::Approval => Urgency::Normal,
        },
        replace_key: notice
            .conversation
            .as_ref()
            .map(|id| format!("{}:{}", notice.kind.tag(), id.as_str())),
        conversation: notice.conversation.clone(),
        open_label: tr("notify.action.open").to_string(),
    }
}

/// Escapes text for a server that interprets body markup.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The id of one notification, given by the [`Ledger`] and kept for as long
/// as the notification lives: showing a tag again replaces it in place.
pub type Tag = u64;

/// A click on a notification: bring the window forward and open this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    /// The account the notification was for.
    pub account: AccountId,
    /// The conversation to open, if any.
    pub conversation: Option<ContextId>,
}

/// Whether the platform lets this app show notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Permission {
    /// Not known (yet), or the platform does not ask.
    #[default]
    Unknown,
    /// Allowed.
    Granted,
    /// The user turned notifications off for the app in the system settings.
    Denied,
    /// This build cannot show any (macOS: not running from the registered
    /// app bundle).
    Unavailable,
}

/// What a platform sender reports, from any thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformEvent {
    /// The user clicked the notification.
    Clicked(Tag),
    /// The notification is gone (dismissed, expired or cleared).
    Closed(Tag),
    /// What the platform allows changed or became known.
    Permission(Permission),
}

/// Where a platform sender reports events (from any thread).
#[derive(Clone)]
pub struct EventSink {
    sender: mpsc::Sender<PlatformEvent>,
    wake: SourceWake,
}

impl EventSink {
    /// A sink and the receiving end the window drains when woken.
    pub fn channel() -> (Self, mpsc::Receiver<PlatformEvent>, SourceWake) {
        let (sender, receiver) = mpsc::channel();
        let wake = SourceWake::default();
        (Self { sender, wake: wake.clone() }, receiver, wake)
    }

    /// Reports an event.
    pub fn send(&self, event: PlatformEvent) {
        if self.sender.send(event).is_ok() {
            self.wake.notify();
        }
    }
}

/// Hands notifications to the platform. Never blocks the caller; failures
/// are logged (never with a name or text), not returned.
pub trait Notifier {
    /// Shows `shown` as `tag`; a tag shown before is replaced in place.
    fn show(&self, tag: Tag, shown: &Shown);

    /// Takes back these notifications, delivered or still on their way, and
    /// releases what the platform held for them.
    fn withdraw(&self, tags: &[Tag]);

    /// At quit, after the last [`Notifier::withdraw`]: takes back whatever
    /// this sender still shows, and resolves once the platform has done
    /// everything asked so far. The caller bounds the wait ([`QUIT_WAIT`]).
    fn finish(&self) -> Finish {
        Box::pin(async {})
    }
}

/// What [`Notifier::finish`] returns.
pub type Finish = Pin<Box<dyn Future<Output = ()>>>;

/// Shows nothing (platforms without a sender, a bare macOS binary, tests).
#[derive(Debug, Default)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn show(&self, _: Tag, _: &Shown) {}
    fn withdraw(&self, _: &[Tag]) {}
}

/// The sender of this platform; its tasks run on `executor`.
pub fn platform_notifier(sink: EventSink, executor: &BackgroundExecutor) -> Box<dyn Notifier> {
    #[cfg(target_os = "linux")]
    {
        linux::LinuxNotifier::start(sink, executor)
    }
    #[cfg(target_os = "macos")]
    {
        macos::MacNotifier::start(sink, executor)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (sink, executor);
        Box::new(NoopNotifier)
    }
}

/// What the ledger asks the platform to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Show (or replace in place) this notification.
    Show(Tag, Shown),
    /// Take these back.
    Withdraw(Vec<Tag>),
}

/// One notification the ledger keeps: delivered, waiting for its cool-down
/// or for the rate cap, or both (a replacement waiting).
#[derive(Debug, Clone)]
struct Slot {
    account: AccountId,
    key: String,
    conversation: Option<ContextId>,
    /// Whether the platform was asked to show it (and not told it is gone).
    delivered: bool,
    /// When it was last presented.
    shown_at: Option<Instant>,
    /// The newest content not presented yet.
    pending: Option<Shown>,
    /// Whether its conversation was seen unread since it was kept (a read
    /// afterwards takes it back).
    saw_unread: bool,
}

/// Which notifications exist, per account and conversation, and when the
/// next one may be presented. Pure: time is passed in, commands come out.
#[derive(Debug, Default)]
pub struct Ledger {
    next: Tag,
    slots: BTreeMap<Tag, Slot>,
    /// Presentations within the last [`RATE_WINDOW`].
    recent: VecDeque<Instant>,
}

impl Ledger {
    /// Offers `shown` for `account`: replaces what that account shows for
    /// the same conversation and kind, presented now or once the cool-down
    /// and the rate cap allow.
    pub fn offer(&mut self, account: &AccountId, shown: Shown, now: Instant) -> Vec<Command> {
        let mut commands = Vec::new();
        let key = shown.replace_key.clone().unwrap_or_else(|| format!("once:{}", self.next));
        let existing = self
            .slots
            .iter()
            .find(|(_, slot)| slot.account == *account && slot.key == key)
            .map(|(tag, _)| *tag);
        let tag = match existing {
            Some(tag) => tag,
            None => {
                if self.slots.len() >= MAX_LIVE
                    && let Some(oldest) = self.slots.keys().next().copied()
                {
                    commands.extend(self.forget(&[oldest]));
                }
                let tag = self.next;
                self.next += 1;
                self.slots.insert(
                    tag,
                    Slot {
                        account: account.clone(),
                        key,
                        conversation: shown.conversation.clone(),
                        delivered: false,
                        shown_at: None,
                        pending: None,
                        saw_unread: false,
                    },
                );
                tag
            }
        };
        if let Some(slot) = self.slots.get_mut(&tag) {
            slot.pending = Some(shown);
        }
        commands.extend(self.present(tag, now));
        commands
    }

    /// Presents what waits for `tag` when its cool-down and the rate cap
    /// allow.
    fn present(&mut self, tag: Tag, now: Instant) -> Option<Command> {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RATE_WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= RATE_CAP {
            return None;
        }
        let slot = self.slots.get_mut(&tag)?;
        if slot.shown_at.is_some_and(|at| now.saturating_duration_since(at) < COOL_DOWN) {
            return None;
        }
        let shown = slot.pending.take()?;
        slot.delivered = true;
        slot.shown_at = Some(now);
        self.recent.push_back(now);
        Some(Command::Show(tag, shown))
    }

    /// Presents everything that waited and may go now. While the window is
    /// `active` nothing is presented: what waited is dropped.
    pub fn flush(&mut self, now: Instant, active: bool) -> Vec<Command> {
        if active {
            for slot in self.slots.values_mut() {
                slot.pending = None;
            }
            self.slots.retain(|_, slot| slot.delivered);
            return Vec::new();
        }
        let waiting: Vec<Tag> =
            self.slots.iter().filter(|(_, s)| s.pending.is_some()).map(|(t, _)| *t).collect();
        waiting.into_iter().filter_map(|tag| self.present(tag, now)).collect()
    }

    /// When something that waits may be presented, if anything waits.
    pub fn next_due(&self) -> Option<Instant> {
        let rate = (self.recent.len() >= RATE_CAP)
            .then(|| self.recent.front().map(|at| *at + RATE_WINDOW))
            .flatten();
        self.slots
            .values()
            .filter(|slot| slot.pending.is_some())
            .map(|slot| {
                let cool = slot.shown_at.map(|at| at + COOL_DOWN);
                match (cool, rate) {
                    (Some(a), Some(b)) => a.max(b),
                    (a, b) => a.or(b).unwrap_or_else(Instant::now),
                }
            })
            .min()
    }

    /// Drops `tags`; the delivered ones are taken back.
    fn forget(&mut self, tags: &[Tag]) -> Option<Command> {
        let delivered: Vec<Tag> = tags
            .iter()
            .filter_map(|tag| self.slots.remove(tag).filter(|slot| slot.delivered).map(|_| *tag))
            .collect();
        (!delivered.is_empty()).then_some(Command::Withdraw(delivered))
    }

    fn take(&mut self, keep: impl Fn(&Slot) -> bool) -> Vec<Command> {
        let tags: Vec<Tag> =
            self.slots.iter().filter(|(_, slot)| !keep(slot)).map(|(tag, _)| *tag).collect();
        self.forget(&tags).into_iter().collect()
    }

    /// Takes back everything of `account`.
    pub fn withdraw_account(&mut self, account: &AccountId) -> Vec<Command> {
        self.take(|slot| slot.account != *account)
    }

    /// Takes back what `account` shows for `conversation`.
    pub fn withdraw_conversation(
        &mut self,
        account: &AccountId,
        conversation: &ContextId,
    ) -> Vec<Command> {
        self.take(|slot| {
            slot.account != *account || slot.conversation.as_ref() != Some(conversation)
        })
    }

    /// Takes back everything.
    pub fn withdraw_all(&mut self) -> Vec<Command> {
        self.take(|_| false)
    }

    /// The platform says `tag` is gone: it is forgotten, unless a newer
    /// message for it still waits.
    pub fn closed(&mut self, tag: Tag) {
        if let Some(slot) = self.slots.get_mut(&tag) {
            slot.delivered = false;
            if slot.pending.is_none() {
                self.slots.remove(&tag);
            }
        }
    }

    /// The user clicked `tag`: what it opens (it is gone from the screen).
    pub fn clicked(&mut self, tag: Tag) -> Option<Activation> {
        let slot = self.slots.remove(&tag)?;
        Some(Activation { account: slot.account, conversation: slot.conversation })
    }

    /// The accounts that have notifications kept.
    pub fn accounts(&self) -> Vec<AccountId> {
        let mut accounts: Vec<AccountId> =
            self.slots.values().map(|slot| slot.account.clone()).collect();
        accounts.dedup();
        accounts.sort();
        accounts.dedup();
        accounts
    }

    /// Takes back what `account` shows for conversations `store` reports
    /// read (seen unread before and unread no more), muted or removed.
    pub fn reconcile_reads(&mut self, account: &AccountId, store: &Store) -> Vec<Command> {
        let mut gone = Vec::new();
        for (tag, slot) in &mut self.slots {
            if slot.account != *account {
                continue;
            }
            let Some(id) = &slot.conversation else { continue };
            match store.context(id) {
                None => gone.push(*tag),
                Some(context) if context.muted => gone.push(*tag),
                Some(context) if context.unread > 0 => slot.saw_unread = true,
                Some(_) if slot.saw_unread => gone.push(*tag),
                Some(_) => {}
            }
        }
        self.forget(&gone).into_iter().collect()
    }

    /// How many notifications are kept (delivered or waiting).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether nothing is kept.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The tags kept for `account`, oldest first.
    pub fn tags_of(&self, account: &AccountId) -> Vec<Tag> {
        self.slots.iter().filter(|(_, s)| s.account == *account).map(|(t, _)| *t).collect()
    }
}

/// The application's notification service.
pub struct Notifications {
    notifier: Box<dyn Notifier>,
    store: NotificationStore,
    settings: NotificationSettings,
    ledger: Ledger,
    fresh: incoming::Freshness,
    permission: Permission,
    flush: Option<Task<()>>,
}

impl Global for Notifications {}

impl Notifications {
    /// A service sending through `notifier` with choices kept in `store`.
    pub fn new(notifier: Box<dyn Notifier>, store: NotificationStore) -> Self {
        let settings = store.load();
        Self {
            notifier,
            store,
            settings,
            ledger: Ledger::default(),
            fresh: incoming::Freshness::default(),
            permission: Permission::Unknown,
            flush: None,
        }
    }

    /// The preview level in force.
    pub fn preview(&self) -> PreviewLevel {
        self.settings.preview_or_default()
    }

    /// The bookkeeping (read-only).
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    fn run(&mut self, commands: Vec<Command>) {
        for command in commands {
            match command {
                Command::Show(tag, shown) => self.notifier.show(tag, &shown),
                Command::Withdraw(tags) => self.notifier.withdraw(&tags),
            }
        }
    }
}

/// Installs the service for the application window: the platform sender,
/// the saved preview level, and the click-through to `window`.
pub fn install(window: AnyWindowHandle, shell: Entity<Shell>, cx: &mut App) {
    let (sink, events, wake) = EventSink::channel();
    let notifier = platform_notifier(sink, cx.background_executor());
    cx.set_global(Notifications::new(notifier, NotificationStore::default_location()));
    cx.on_app_quit(quit).detach();
    cx.spawn(async move |cx| {
        loop {
            wake.notified().await;
            while let Ok(event) = events.try_recv() {
                let opened = cx.update_window(window, |_, window, cx| match event {
                    PlatformEvent::Clicked(tag) => {
                        let activation = cx.update_global::<Notifications, _>(|service, _| {
                            service.ledger.clicked(tag)
                        });
                        if let Some(activation) = activation {
                            shell.update(cx, |shell, cx| open(shell, &activation, window, cx));
                        }
                    }
                    PlatformEvent::Closed(tag) => {
                        cx.update_global::<Notifications, _>(|service, _| {
                            service.ledger.closed(tag);
                        });
                    }
                    PlatformEvent::Permission(permission) => show_permission(permission, cx),
                });
                if opened.is_err() {
                    return;
                }
            }
        }
    })
    .detach();
}

/// Where a click on a notification leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickRoute {
    /// The account is the rendered one: open the conversation now.
    Open,
    /// Switch to the account (an open background account), then open it.
    Switch,
    /// The account's app lock holds it: its lock page, then (after the
    /// unlock) the conversation.
    Unlock,
    /// The window is held by a lock page or the cover: keep it for when the
    /// workspace shows that account again.
    Wait,
    /// Nothing to open.
    Drop,
}

/// Where a click for `account` leads. `locks` is the store holding every
/// account's app lock, `presented` and `active` the accounts the window
/// presents and renders, `held` whether a lock page or the cover holds the
/// window and `open` whether `account` has a session. Never [`ClickRoute::Open`]
/// or [`ClickRoute::Switch`] for an account its app lock holds.
pub fn click_route(
    locks: &Store,
    presented: Option<&AccountId>,
    active: Option<&AccountId>,
    held: bool,
    open: bool,
    account: &AccountId,
) -> ClickRoute {
    if locks.app_locked(account) {
        // The cover of another held account comes first: nothing is routed
        // over it.
        let covered = presented.is_some_and(|p| p != account && locks.app_lock_holds(p));
        return if covered { ClickRoute::Wait } else { ClickRoute::Unlock };
    }
    if held {
        return ClickRoute::Wait;
    }
    if active == Some(account) {
        return ClickRoute::Open;
    }
    if open && crate::route::may_switch(locks, presented, account) {
        return ClickRoute::Switch;
    }
    ClickRoute::Drop
}

/// Brings the window forward (the user clicked) and shows the conversation
/// of `activation` as [`click_route`] allows.
fn open(
    shell: &mut Shell,
    activation: &Activation,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<Shell>,
) {
    window.activate_window();
    let store = shell.store().clone();
    let route = {
        let handle = store.read(cx);
        click_route(
            handle.entry_store(),
            handle.presented_account(),
            handle.active_account(),
            shell.is_held(),
            handle.account_store(&activation.account).is_some(),
            &activation.account,
        )
    };
    let Some(id) = activation.conversation.clone() else {
        if route == ClickRoute::Unlock {
            let request = crate::route::AccountsRequest::Unlock(activation.account.clone());
            store.update(cx, |handle, cx| handle.request_accounts(request, cx));
        }
        return;
    };
    match route {
        ClickRoute::Open => {
            if shell.is_settings_open() {
                shell.close_settings_now(cx);
            }
            shell
                .workspace()
                .update(cx, |workspace, cx| workspace.select_context(Some(id), window, cx));
        }
        ClickRoute::Switch => {
            shell.defer_conversation(activation.account.clone(), id);
            store.update(cx, |handle, cx| handle.set_active_account(&activation.account, cx));
        }
        ClickRoute::Unlock => {
            shell.defer_conversation(activation.account.clone(), id);
            let request = crate::route::AccountsRequest::Unlock(activation.account.clone());
            store.update(cx, |handle, cx| handle.request_accounts(request, cx));
        }
        ClickRoute::Wait => shell.defer_conversation(activation.account.clone(), id),
        ClickRoute::Drop => {}
    }
}

/// Offers `notices` of `account` at the device's preview level. Does
/// nothing before [`install`]. The caller has checked that the account may
/// show anything (see [`incoming::may_show`]).
pub(crate) fn offer(account: &AccountId, notices: Vec<Notice>, cx: &mut App) {
    if notices.is_empty() || !cx.has_global::<Notifications>() {
        return;
    }
    let now = cx.background_executor().now();
    cx.update_global::<Notifications, _>(|service, _| {
        let level = service.preview();
        for notice in &notices {
            let commands = service.ledger.offer(account, compose(notice, level), now);
            service.run(commands);
        }
    });
    schedule(cx);
}

/// Presents what waited, if the window is still not the active one.
fn flush(cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let now = cx.background_executor().now();
    let active = cx.active_window().is_some();
    cx.update_global::<Notifications, _>(|service, _| {
        service.flush = None;
        let commands = service.ledger.flush(now, active);
        service.run(commands);
    });
    schedule(cx);
}

/// Arms one timer for the next waiting notification.
fn schedule(cx: &mut App) {
    let Some(due) = cx.try_global::<Notifications>().and_then(|s| s.ledger.next_due()) else {
        return;
    };
    let delay = due.saturating_duration_since(cx.background_executor().now());
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(flush);
    });
    cx.update_global::<Notifications, _>(|service, _| service.flush = Some(task));
}

/// Takes back everything `accounts` show (an app lock engaged, a sign-out,
/// a removal). Does nothing before [`install`].
pub fn withdraw_accounts(accounts: &[AccountId], cx: &mut App) {
    if accounts.is_empty() || !cx.has_global::<Notifications>() {
        return;
    }
    cx.update_global::<Notifications, _>(|service, _| {
        for account in accounts {
            let commands = service.ledger.withdraw_account(account);
            service.run(commands);
        }
    });
}

/// Takes back what `account` shows for `conversation` (it was opened or
/// read). Does nothing before [`install`].
pub fn withdraw_conversation(account: &AccountId, conversation: &ContextId, cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    cx.update_global::<Notifications, _>(|service, _| {
        let commands = service.ledger.withdraw_conversation(account, conversation);
        service.run(commands);
    });
}

/// At quit: takes back everything shown, of every account, and drops what
/// waits; the returned future resolves when the platform has finished or
/// after [`QUIT_WAIT`], whichever comes first. Does nothing before
/// [`install`].
pub fn quit(cx: &mut App) -> impl Future<Output = ()> + use<> {
    let finished: Option<Finish> = cx.has_global::<Notifications>().then(|| {
        cx.update_global::<Notifications, _>(|service, _| {
            service.flush = None;
            service.fresh.drop_all_pending();
            let commands = service.ledger.withdraw_all();
            service.run(commands);
            service.notifier.finish()
        })
    });
    let timer = cx.background_executor().timer(QUIT_WAIT);
    async move {
        if let Some(finished) = finished {
            first_of(finished, timer).await;
        }
    }
}

/// Resolves when `a` or `b` does.
async fn first_of(mut a: Finish, b: impl Future<Output = ()>) {
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(|cx| {
        if a.as_mut().poll(cx).is_ready() || b.as_mut().poll(cx).is_ready() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Changes and saves the preview level; a lower level takes back
/// everything already shown.
pub fn set_preview(level: PreviewLevel, cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let service = cx.global_mut::<Notifications>();
    let lower = level.reveals() < service.preview().reveals();
    service.settings.preview = Some(level);
    if lower {
        let commands = service.ledger.withdraw_all();
        service.run(commands);
    }
    if let Err(error) = service.store.save(&service.settings) {
        app_log::warn(&format!("cannot save the notification choice: {error}"));
    }
    cx.refresh_windows();
}

/// The preview level in force (the default before [`install`]).
pub fn preview_level(cx: &App) -> PreviewLevel {
    cx.try_global::<Notifications>().map(Notifications::preview).unwrap_or_default()
}

/// What the platform allows, as last reported.
pub fn permission(cx: &App) -> Permission {
    cx.try_global::<Notifications>().map_or(Permission::Unknown, |s| s.permission)
}

/// Records what the platform allows (the platform senders report it through
/// [`PlatformEvent::Permission`]; captures of Settings set it directly).
/// Does nothing before [`install`].
pub fn show_permission(permission: Permission, cx: &mut App) {
    if cx.has_global::<Notifications>() {
        cx.global_mut::<Notifications>().permission = permission;
    }
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    const SENDER: &str = "Mira Okafor";
    const TEXT: &str = "the vault code is 4417";

    fn notice(kind: NoticeKind) -> Notice {
        Notice {
            kind,
            conversation: Some(ContextId::new("ctx-1")),
            sender: Some(SENDER.into()),
            text: Some(TEXT.into()),
            ..Notice::default()
        }
    }

    fn shows(shown: &Shown, needle: &str) -> bool {
        shown.summary.contains(needle) || shown.body.contains(needle)
    }

    #[test]
    fn each_level_reveals_only_what_it_allows() {
        for kind in [NoticeKind::Message, NoticeKind::Approval, NoticeKind::Call] {
            let full = compose(&notice(kind), PreviewLevel::SenderAndText);
            assert!(shows(&full, SENDER) && shows(&full, TEXT), "{kind:?}: {full:?}");

            let sender = compose(&notice(kind), PreviewLevel::SenderOnly);
            assert!(shows(&sender, SENDER), "{kind:?}: {sender:?}");
            assert!(!shows(&sender, TEXT), "{kind:?}: no text at sender only: {sender:?}");

            let generic = compose(&notice(kind), PreviewLevel::Generic);
            assert!(!shows(&generic, SENDER) && !shows(&generic, TEXT), "{kind:?}: {generic:?}");
            assert!(!generic.summary.is_empty(), "a generic line is still shown");
        }
    }

    #[test]
    fn transient_whenever_content_is_shown() {
        let variants = [
            notice(NoticeKind::Message),
            Notice { text: None, ..notice(NoticeKind::Message) },
            Notice { sender: None, ..notice(NoticeKind::Message) },
            Notice {
                sender: Some("  ".into()),
                text: Some(String::new()),
                ..notice(NoticeKind::Call)
            },
            notice(NoticeKind::Approval),
            notice(NoticeKind::Call),
        ];
        for n in &variants {
            for level in PreviewLevel::ALL {
                let shown = compose(n, level);
                let content = [n.sender.as_deref(), n.text.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .any(|v| shows(&shown, v));
                assert_eq!(shown.transient, content, "{level:?} {n:?}: {shown:?}");
            }
        }
        // A generic notice may be kept in a history.
        assert!(!compose(&notice(NoticeKind::Message), PreviewLevel::Generic).transient);
    }

    #[test]
    fn the_default_level_shows_neither_sender_nor_text() {
        let group = Notice {
            group: Some("Night shift".into()),
            agent: true,
            ..notice(NoticeKind::Message)
        };
        for n in [notice(NoticeKind::Message), group] {
            let shown = compose(&n, PreviewLevel::default());
            assert!(!shows(&shown, TEXT) && !shows(&shown, SENDER), "{shown:?}");
            assert!(!shows(&shown, "Night shift") && !shows(&shown, "AI"), "{shown:?}");
            assert_eq!(shown.summary, tr("notify.message.title").to_string());
            assert!(shown.body.is_empty());
            assert!(!shown.transient);
        }
    }

    #[test]
    fn agents_carry_the_marker_and_groups_their_name() {
        let agent = Notice { agent: true, ..notice(NoticeKind::Message) };
        for level in [PreviewLevel::SenderAndText, PreviewLevel::SenderOnly] {
            let shown = compose(&agent, level);
            assert_eq!(shown.summary, format!("{SENDER} (AI)"), "{level:?}");
            let approval = compose(&Notice { agent: true, ..notice(NoticeKind::Approval) }, level);
            assert!(approval.summary.contains(&format!("{SENDER} (AI)")), "{approval:?}");
        }
        let group = Notice { group: Some("Night shift".into()), ..notice(NoticeKind::Message) };
        let shown = compose(&group, PreviewLevel::SenderOnly);
        assert_eq!(shown.summary, format!("{SENDER} in Night shift"));
        let both = Notice { agent: true, ..group };
        let shown = compose(&both, PreviewLevel::SenderAndText);
        assert_eq!(shown.summary, format!("{SENDER} (AI) in Night shift"));
        assert_eq!(shown.body, TEXT);
        // The macOS title carries the sender, the subtitle the group.
        assert_eq!(shown.title, format!("{SENDER} (AI)"));
        assert_eq!(shown.subtitle.as_deref(), Some("Night shift"));
    }

    #[test]
    fn the_title_and_subtitle_reveal_no_more_than_the_summary() {
        let group = Notice { group: Some("Night shift".into()), ..notice(NoticeKind::Message) };
        let direct = notice(NoticeKind::Message);
        for level in PreviewLevel::ALL {
            let shown = compose(&direct, level);
            assert_eq!(shown.title, shown.summary, "{level:?}");
            assert_eq!(shown.subtitle, None, "{level:?}");
        }
        let generic = compose(&group, PreviewLevel::Generic);
        assert_eq!(generic.title, tr("notify.message.title").to_string());
        assert_eq!(generic.subtitle, None, "the generic level never names the group");
        let approval = Notice { group: Some("Night shift".into()), ..notice(NoticeKind::Approval) };
        let shown = compose(&approval, PreviewLevel::SenderOnly);
        assert_eq!(shown.subtitle, None);
        assert_eq!(shown.title, shown.summary);
        // A long sender name never hides the group on macOS.
        let long = Notice { sender: Some("x".repeat(200)), ..group };
        let shown = compose(&long, PreviewLevel::SenderOnly);
        assert_eq!(shown.subtitle.as_deref(), Some("Night shift"));
        assert!(!shown.title.contains("Night shift"));
    }

    #[test]
    fn names_and_text_are_cleaned_and_capped() {
        let hostile = Notice {
            sender: Some(format!("Mira\u{202E}gnp.exe\u{2066}\n\u{7}{}", "x".repeat(200))),
            group: Some("Ops\u{200F}\r\nteam".into()),
            text: Some("line one\n\u{202D}line\u{1b}[31m two".into()),
            ..notice(NoticeKind::Message)
        };
        let shown = compose(&hostile, PreviewLevel::SenderAndText);
        for c in shown.summary.chars().chain(shown.body.chars()) {
            assert!(!reorders(c), "no bidi control: {shown:?}");
            assert!(c == '\n' || !c.is_control(), "no control: {shown:?}");
        }
        assert!(!shown.summary.contains('\n'), "names are one line: {shown:?}");
        assert_eq!(shown.body, "line one\nline[31m two");
        let sender = clean_name(hostile.sender.as_deref().unwrap_or_default());
        assert_eq!(sender.graphemes(true).count(), NAME_GRAPHEMES + 1);
        assert!(sender.ends_with('\u{2026}'));
        // Also at the level that shows the sender only.
        let named = compose(&hostile, PreviewLevel::SenderOnly);
        assert!(named.summary.chars().all(|c| !reorders(c) && !c.is_control()), "{named:?}");
    }

    #[test]
    fn urgency_replacement_and_click_target() {
        let call = compose(&notice(NoticeKind::Call), PreviewLevel::SenderOnly);
        assert_eq!(call.urgency, Urgency::Critical);
        let message = compose(&notice(NoticeKind::Message), PreviewLevel::SenderOnly);
        assert_eq!(message.urgency, Urgency::Normal);
        assert_eq!(message.replace_key.as_deref(), Some("message:ctx-1"));
        assert_eq!(
            call.replace_key.as_deref(),
            Some("call:ctx-1"),
            "kinds do not replace each other"
        );
        assert_eq!(message.conversation, Some(ContextId::new("ctx-1")));
        assert!(!message.open_label.is_empty());
        let loose = Notice { conversation: None, ..notice(NoticeKind::Approval) };
        assert_eq!(compose(&loose, PreviewLevel::Generic).replace_key, None);
    }

    #[test]
    fn previews_are_short_and_clean() {
        let long = "word ".repeat(100);
        let shown = preview(&long);
        assert_eq!(shown.graphemes(true).count(), PREVIEW_GRAPHEMES + 1);
        assert!(shown.ends_with('\u{2026}'));
        assert_eq!(preview("a\u{7}b\nc\u{1b}[31m"), "ab\nc[31m");
        assert_eq!(preview("  short  "), "short");
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape_markup("<b>a & 'b'</b>"), "&lt;b&gt;a &amp; &#39;b&#39;&lt;/b&gt;");
    }

    #[test]
    fn platform_events_reach_the_receiver_and_wake_it() {
        let (sink, events, _wake) = EventSink::channel();
        std::thread::spawn({
            let sink = sink.clone();
            move || sink.send(PlatformEvent::Clicked(7))
        })
        .join()
        .expect("thread");
        assert_eq!(events.try_recv().ok(), Some(PlatformEvent::Clicked(7)));
    }

    fn shown_for(conversation: &str, body: &str) -> Shown {
        let n = Notice {
            conversation: Some(ContextId::new(conversation)),
            text: Some(body.into()),
            ..notice(NoticeKind::Message)
        };
        compose(&n, PreviewLevel::SenderAndText)
    }

    fn shows_of(commands: &[Command]) -> Vec<Tag> {
        commands
            .iter()
            .filter_map(|c| match c {
                Command::Show(tag, _) => Some(*tag),
                Command::Withdraw(_) => None,
            })
            .collect()
    }

    fn withdrawn(commands: &[Command]) -> Vec<Tag> {
        commands
            .iter()
            .flat_map(|c| match c {
                Command::Withdraw(tags) => tags.clone(),
                Command::Show(..) => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn one_conversation_stays_one_bounded_notification() {
        let t0 = Instant::now();
        let account = AccountId::new("acct-1");
        let mut ledger = Ledger::default();
        let first = ledger.offer(&account, shown_for("c1", "m0"), t0);
        assert_eq!(shows_of(&first), vec![0]);
        // A burst inside the cool-down: nothing more is presented, one slot.
        for n in 1..200 {
            let at = t0 + Duration::from_millis(n * 10);
            assert!(ledger.offer(&account, shown_for("c1", &format!("m{n}")), at).is_empty());
        }
        assert_eq!(ledger.len(), 1, "one notification per conversation");
        // After the cool-down the newest is shown once, in place (same tag).
        let due = ledger.next_due().expect("a replacement waits");
        assert_eq!(due, t0 + COOL_DOWN);
        let flushed = ledger.flush(due, false);
        assert_eq!(flushed.len(), 1);
        match &flushed[0] {
            Command::Show(tag, shown) => {
                assert_eq!(*tag, 0, "replaced in place");
                assert_eq!(shown.body, "m199", "the newest message");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(ledger.next_due().is_none());
        assert!(ledger.flush(due + COOL_DOWN, false).is_empty());
    }

    #[test]
    fn the_global_cap_and_the_live_cap_hold() {
        let t0 = Instant::now();
        let account = AccountId::new("acct-1");
        let mut ledger = Ledger::default();
        let mut shown = 0;
        for n in 0..(MAX_LIVE + 10) {
            shown += shows_of(&ledger.offer(&account, shown_for(&format!("c{n}"), "hi"), t0)).len();
        }
        assert_eq!(shown, RATE_CAP, "at most the cap within the window");
        assert!(ledger.len() <= MAX_LIVE, "bounded bookkeeping: {}", ledger.len());
        // The rest is presented as the window moves on, still within the cap.
        let later = ledger.flush(t0 + RATE_WINDOW, false);
        assert_eq!(shows_of(&later).len(), RATE_CAP);
        // Past the live cap the oldest delivered one was taken back.
        let mut ledger = Ledger::default();
        let mut taken = Vec::new();
        for n in 0..=MAX_LIVE {
            let at = t0 + RATE_WINDOW * u32::try_from(n).unwrap_or(0);
            taken.extend(withdrawn(&ledger.offer(&account, shown_for(&format!("c{n}"), "hi"), at)));
        }
        assert_eq!(taken, vec![0]);
        assert_eq!(ledger.len(), MAX_LIVE);
    }

    #[test]
    fn nothing_waits_while_the_window_is_active() {
        let t0 = Instant::now();
        let account = AccountId::new("acct-1");
        let mut ledger = Ledger::default();
        ledger.offer(&account, shown_for("c1", "a"), t0);
        ledger.offer(&account, shown_for("c1", "b"), t0 + Duration::from_secs(1));
        assert!(ledger.flush(t0 + COOL_DOWN, true).is_empty());
        assert!(ledger.next_due().is_none());
        assert_eq!(ledger.len(), 1, "the delivered one stays until taken back");
    }

    #[test]
    fn withdraw_on_lock_read_sign_out_and_level_names_the_right_tags() {
        let t0 = Instant::now();
        let a = AccountId::new("acct-a");
        let b = AccountId::new("acct-b");
        let mut ledger = Ledger::default();
        let step = |n: u64| t0 + Duration::from_secs(n);
        ledger.offer(&a, shown_for("c1", "x"), step(0)); // tag 0
        ledger.offer(&a, shown_for("c2", "x"), step(1)); // tag 1
        ledger.offer(&b, shown_for("c1", "x"), step(2)); // tag 2
        ledger.offer(&b, shown_for("c3", "x"), step(3)); // tag 3
        // Read: only that account's conversation.
        assert_eq!(withdrawn(&ledger.withdraw_conversation(&a, &ContextId::new("c1"))), vec![0]);
        // Lock (or sign-out): everything of that account, nothing else.
        assert_eq!(withdrawn(&ledger.withdraw_account(&b)), vec![2, 3]);
        assert_eq!(ledger.tags_of(&a), vec![1]);
        assert!(ledger.withdraw_account(&b).is_empty(), "nothing left to take back");
        // A waiting replacement of a locked account goes too, without a call.
        ledger.offer(&a, shown_for("c2", "y"), step(4));
        assert_eq!(withdrawn(&ledger.withdraw_account(&a)), vec![1]);
        assert!(ledger.next_due().is_none());
        // A lower level: everything.
        ledger.offer(&a, shown_for("c9", "x"), step(100));
        ledger.offer(&b, shown_for("c9", "x"), step(101));
        assert_eq!(withdrawn(&ledger.withdraw_all()).len(), 2);
        assert!(ledger.is_empty());
    }

    #[test]
    fn closed_and_clicked_release_the_slot() {
        let t0 = Instant::now();
        let a = AccountId::new("acct-a");
        let mut ledger = Ledger::default();
        ledger.offer(&a, shown_for("c1", "x"), t0);
        ledger.offer(&a, shown_for("c2", "x"), t0);
        ledger.closed(0);
        assert_eq!(ledger.tags_of(&a), vec![1]);
        let click = ledger.clicked(1).expect("known tag");
        assert_eq!(
            click,
            Activation { account: a.clone(), conversation: Some(ContextId::new("c2")) }
        );
        assert!(ledger.is_empty());
        assert_eq!(ledger.clicked(1), None);
    }

    /// The platform seam: records what it was asked, and how often it was
    /// asked to finish.
    #[derive(Clone, Default)]
    struct FakeSender(Rc<RefCell<Vec<Command>>>, Rc<std::cell::Cell<u32>>);

    impl Notifier for FakeSender {
        fn show(&self, tag: Tag, shown: &Shown) {
            self.0.borrow_mut().push(Command::Show(tag, shown.clone()));
        }
        fn withdraw(&self, tags: &[Tag]) {
            self.0.borrow_mut().push(Command::Withdraw(tags.to_vec()));
        }
        fn finish(&self) -> Finish {
            let finished = self.1.clone();
            // Only once everything was withdrawn before it.
            let withdrawn = self.0.borrow().iter().any(|c| matches!(c, Command::Withdraw(_)));
            Box::pin(async move {
                if withdrawn {
                    finished.set(finished.get() + 1);
                }
            })
        }
    }

    #[gpui_kit::test]
    async fn quitting_takes_everything_back_and_waits_for_the_platform(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let fake = FakeSender::default();
        let (calls, finished) = (fake.0.clone(), fake.1.clone());
        let a = AccountId::new("acct-a");
        let b = AccountId::new("acct-b");
        let quitting = cx.update(|cx| {
            cx.set_global(Notifications::new(Box::new(fake), NotificationStore::in_memory()));
            set_preview(PreviewLevel::SenderOnly, cx);
            let n = |c: &str| Notice {
                conversation: Some(ContextId::new(c)),
                ..notice(NoticeKind::Message)
            };
            // Account B locks with a card on screen: it goes at once.
            offer(&a, vec![n("c1"), n("c2")], cx);
            offer(&b, vec![n("c1")], cx);
            withdraw_accounts(std::slice::from_ref(&b), cx);
            // A waiting replacement of A, and an announcement waiting for its
            // row: neither survives the quit.
            offer(&a, vec![n("c1")], cx);
            cx.update_global::<Notifications, _>(|service, _| {
                let seen = service.fresh.of(&a);
                let arrived = incoming::Arrivals {
                    announced: [(ramflux_desktop_core::MomentId::new("m"), 9)].into(),
                };
                let store = Store::new();
                assert!(incoming::notices(&store, seen, true, &arrived, Instant::now()).is_empty());
            });
            quit(cx)
        });
        quitting.await;
        assert_eq!(finished.get(), 1, "the platform was asked to finish after the withdrawals");
        cx.update(|cx| {
            let service = cx.global::<Notifications>();
            assert!(service.ledger().is_empty(), "nothing is kept");
            assert!(service.flush.is_none(), "nothing waits to be presented");
        });
        let mut withdrawn: Vec<Tag> = calls
            .borrow()
            .iter()
            .flat_map(|c| match c {
                Command::Withdraw(tags) => tags.clone(),
                Command::Show(..) => Vec::new(),
            })
            .collect();
        withdrawn.sort_unstable();
        assert_eq!(withdrawn, vec![0, 1, 2], "every card shown, of every account");
        // Quitting again (nothing installed changes) still resolves.
        cx.update(quit).await;
        assert_eq!(finished.get(), 2);
    }

    #[gpui_kit::test]
    async fn quitting_before_install_does_nothing(cx: &mut gpui_kit::TestAppContext) {
        cx.update(quit).await;
    }

    #[gpui_kit::test]
    fn the_service_calls_the_platform_seam_with_the_right_tags(cx: &mut gpui_kit::TestAppContext) {
        let fake = FakeSender::default();
        let calls = fake.0.clone();
        cx.update(|cx| {
            cx.set_global(Notifications::new(Box::new(fake), NotificationStore::in_memory()));
            set_preview(PreviewLevel::SenderOnly, cx);
            let a = AccountId::new("acct-a");
            let b = AccountId::new("acct-b");
            let n = |c: &str| Notice {
                conversation: Some(ContextId::new(c)),
                ..notice(NoticeKind::Message)
            };
            offer(&a, vec![n("c1"), n("c2")], cx);
            offer(&b, vec![n("c1")], cx);
            withdraw_conversation(&a, &ContextId::new("c2"), cx);
            withdraw_accounts(std::slice::from_ref(&b), cx);
            // Lowering the level takes back the rest.
            set_preview(PreviewLevel::Generic, cx);
            // Raising it again takes nothing back.
            set_preview(PreviewLevel::SenderAndText, cx);
        });
        let calls = calls.borrow();
        let shows: Vec<Tag> = shows_of(&calls);
        assert_eq!(shows, vec![0, 1, 2]);
        assert!(calls.iter().all(|c| match c {
            Command::Show(_, shown) => !shown.body.contains(TEXT),
            Command::Withdraw(_) => true,
        }));
        let withdraws: Vec<Vec<Tag>> = calls
            .iter()
            .filter_map(|c| match c {
                Command::Withdraw(tags) => Some(tags.clone()),
                Command::Show(..) => None,
            })
            .collect();
        assert_eq!(withdraws, vec![vec![1], vec![2], vec![0]]);
    }

    fn lock_store(locked: &[&str], held_presented: Option<&str>) -> Store {
        let mut store = Store::new();
        let mut seq = 0;
        let mut apply = |event: ramflux_desktop_core::DomainEvent| {
            seq += 1;
            store
                .apply(&ramflux_desktop_core::EventEnvelope::new(
                    seq,
                    ramflux_desktop_core::Timestamp(0),
                    event,
                ))
                .expect("apply");
        };
        for id in ["acct-a", "acct-b"] {
            let account: ramflux_desktop_core::Account =
                serde_json::from_value(serde_json::json!({
                    "id": id, "label": id, "lock_state": "Unlocked",
                }))
                .expect("account");
            apply(ramflux_desktop_core::DomainEvent::AccountUpdated(account));
            let state = if locked.contains(&id) { "locked" } else { "unlocked" };
            let reason = if held_presented == Some(id) { "timeout" } else { "manual" };
            let lock: ramflux_desktop_core::AppLock = serde_json::from_value(serde_json::json!({
                "enabled": true, "timeout_ms": 0, "state": state, "reason": reason,
            }))
            .expect("lock");
            apply(ramflux_desktop_core::DomainEvent::AppLockChanged {
                account_id: AccountId::new(id),
                lock,
            });
        }
        store
    }

    #[test]
    fn a_click_never_opens_a_locked_account() {
        let a = AccountId::new("acct-a");
        let b = AccountId::new("acct-b");
        // B is locked, A is shown: B's lock page, then its conversation.
        let locks = lock_store(&["acct-b"], None);
        assert_eq!(click_route(&locks, Some(&a), Some(&a), false, false, &b), ClickRoute::Unlock);
        // Even when B still had a session and were the rendered account.
        assert_eq!(click_route(&locks, Some(&b), Some(&b), false, true, &b), ClickRoute::Unlock);
        // The cover of a held presented account comes first.
        let locks = lock_store(&["acct-a", "acct-b"], Some("acct-a"));
        assert_eq!(click_route(&locks, Some(&a), None, true, false, &b), ClickRoute::Wait);
        // Open accounts: the rendered one opens, a background one switches.
        let locks = lock_store(&[], None);
        assert_eq!(click_route(&locks, Some(&a), Some(&a), false, true, &a), ClickRoute::Open);
        assert_eq!(click_route(&locks, Some(&a), Some(&a), false, true, &b), ClickRoute::Switch);
        assert_eq!(click_route(&locks, Some(&a), Some(&a), false, false, &b), ClickRoute::Drop);
        // A lock page of another account holds the window: wait.
        assert_eq!(click_route(&locks, Some(&a), Some(&a), true, true, &a), ClickRoute::Wait);
    }
}
