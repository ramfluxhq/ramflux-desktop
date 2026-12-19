// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Operating-system notifications with preview privacy.
//!
//! A [`Notice`] says what happened (a message, an approval request, an
//! incoming call), in which conversation and from whom. [`compose`] decides,
//! from the device's [`PreviewLevel`], what the notification shows; the
//! [`Ledger`] decides when it may be shown and keeps every delivered
//! notification per account and conversation so it can be taken back; it
//! holds a [`Candidate`] (which message), never text. The [`gate`] decides,
//! at the moment of showing and from the current state, whether it may be
//! shown at all, composes it then, and is the only caller of a
//! [`Notifier`], which hands it to the platform. The decision and the
//! bookkeeping are platform-neutral and unit-tested; only delivery is per
//! platform:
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
//! What offers a notice is [`incoming`]: a message the daemon announced as
//! received, in a direct or group conversation, or an incoming call while it
//! rings. Whether it appears is the [`gate`]'s decision when it is due: never
//! for an account whose app lock is engaged or not known yet (also one that
//! engaged during a sleep, or one not read again since the daemon came back),
//! while the window waits for the daemon after coming back (for an account
//! whose lock is on), while the daemon is not connected, or while the window
//! is the active one. An incoming call notification is withdrawn as soon as
//! the call leaves `IncomingRinging`.
//!
//! Taking back: [`sweep`] runs at every store wake, before every timer
//! flush, when the resume hold starts and when the computer wakes from
//! sleep, and takes back everything shown, held back or waiting for every
//! account the [`gate`] does not allow any more: its app lock engaged or its
//! state unknown (also when the daemon's report of an open lock stopped
//! vouching for it, as after a sleep past its deadline), the resume hold, its
//! session gone, or the daemon not connected (then every account). Cards the
//! platform reported closed are taken back too (macOS may report one closed
//! while Notification Center still lists it). When an account signs out or is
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

pub mod gate;
pub mod incoming;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod server;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::mpsc;
use std::task::Poll;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, BorrowAppContext as _, Entity,
    Global, Subscription, Task, WeakEntity,
};
use ramflux_desktop_core::source::SourceWake;
use ramflux_desktop_core::{AccountId, ContextId, MomentId, Store};
use ramflux_desktop_sdk::local::{NotificationSettings, NotificationStore, PreviewLevel, app_log};
use unicode_segmentation::UnicodeSegmentation as _;

pub use gate::Admitted;
use gate::{Gate, HandleView, NoView, ShowView};

use crate::app::StoreHandle;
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
    /// PRX erased its copy of a conversation the user deleted for everyone.
    Erased,
}

impl NoticeKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Approval => "approval",
            Self::Call => "call",
            Self::Erased => "erased",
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
        PreviewLevel::SenderAndText => notice.text.as_deref().and_then(|raw| {
            // Defense-in-depth: never expose an MLS group invite bearer link in
            // an OS notification body regardless of how the notice was built.
            if ramflux_desktop_core::mls_group::contains_invite_link(raw) {
                Some(tr("group.invite.dm_card_title").to_string())
            } else {
                let cleaned = preview(raw);
                (!cleaned.is_empty()).then_some(cleaned)
            }
        }),
        _ => None,
    };
    let title = match notice.kind {
        NoticeKind::Message => tr("notify.message.title"),
        NoticeKind::Approval => tr("notify.approval.title"),
        NoticeKind::Call => tr("notify.call.title"),
        NoticeKind::Erased => tr("notify.erased.title"),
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
        (NoticeKind::Erased, _) | (_, None) => title.clone(),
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
            NoticeKind::Message | NoticeKind::Approval | NoticeKind::Erased => Urgency::Normal,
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
    /// Shows what the gate admitted as `tag`; a tag shown before is
    /// replaced in place. Only the [`gate`] can call it: nothing else can
    /// make its argument.
    fn show(&self, tag: Tag, admitted: &Admitted);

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
    fn show(&self, _: Tag, _: &Admitted) {}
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

/// What the ledger asks the platform to do. The ledger never shows
/// anything: showing is the [`gate`]'s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Take these back.
    Withdraw(Vec<Tag>),
}

/// What may be shown once it is due and the [`gate`] admits it: a reference
/// to the message, never its text (that is composed at the moment of
/// showing, from the message as it is then).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// What it is about.
    pub kind: NoticeKind,
    /// The conversation it belongs to.
    pub conversation: ContextId,
    /// The message.
    pub moment: MomentId,
}

impl Candidate {
    /// One live notification per key and account (per conversation and
    /// kind).
    fn key(&self) -> String {
        format!("{}:{}", self.kind.tag(), self.conversation.as_str())
    }
}

/// One notification the ledger keeps: delivered, waiting for its cool-down
/// or for the rate cap, or both (a replacement waiting).
#[derive(Debug, Clone)]
struct Slot {
    account: AccountId,
    kind: NoticeKind,
    key: String,
    conversation: Option<ContextId>,
    /// Whether the platform was asked to show it (and not told it is gone).
    delivered: bool,
    /// When it was last presented.
    shown_at: Option<Instant>,
    /// The newest message not presented yet.
    pending: Option<Candidate>,
    /// The message presented last.
    last_moment: Option<MomentId>,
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
    /// Tags the platform reported closed, per account (at most [`MAX_LIVE`]
    /// each, the oldest dropped first): a report may come early, so they
    /// are still taken back with their account.
    residue: BTreeMap<AccountId, VecDeque<Tag>>,
}

impl Ledger {
    /// Offers `candidate` for `account`: it replaces what that account holds
    /// back for the same conversation and kind, and is presented once the
    /// cool-down and the rate cap allow and the [`gate`] admits it. Making
    /// room past [`MAX_LIVE`] takes the oldest back.
    pub fn offer(&mut self, account: &AccountId, candidate: Candidate) -> Vec<Command> {
        let mut commands = Vec::new();
        let key = candidate.key();
        let existing = self
            .slots
            .iter()
            .find(|(_, slot)| slot.account == *account && slot.key == key)
            .map(|(tag, _)| *tag);
        let tag = match existing {
            Some(tag) => tag,
            None => {
                // Calls are exempt from MAX_LIVE eviction: never evict a live
                // incoming call to make room for a busy chat, and prefer
                // evicting the oldest non-call slot when at capacity.
                if self.slots.len() >= MAX_LIVE
                    && let Some(oldest) = self
                        .slots
                        .iter()
                        .find(|(_, slot)| slot.kind != NoticeKind::Call)
                        .map(|(tag, _)| *tag)
                {
                    commands.extend(self.forget(&[oldest]));
                }
                let tag = self.next;
                self.next += 1;
                self.slots.insert(
                    tag,
                    Slot {
                        account: account.clone(),
                        kind: candidate.kind,
                        key,
                        conversation: Some(candidate.conversation.clone()),
                        delivered: false,
                        shown_at: None,
                        pending: None,
                        last_moment: None,
                        saw_unread: false,
                    },
                );
                tag
            }
        };
        if let Some(slot) = self.slots.get_mut(&tag) {
            slot.pending = Some(candidate);
        }
        commands
    }

    /// The next candidate the cool-down and the rate cap let go at `now`,
    /// taken out of its slot (so it is never returned twice), with its tag
    /// and account. Incoming calls bypass `RATE_CAP` and `COOL_DOWN` and are
    /// always prioritized ahead of ordinary messages.
    pub fn next_ready(&mut self, now: Instant) -> Option<(Tag, AccountId, Candidate)> {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RATE_WINDOW)
        {
            self.recent.pop_front();
        }
        if let Some((tag, slot)) = self
            .slots
            .iter_mut()
            .find(|(_, slot)| slot.kind == NoticeKind::Call && slot.pending.is_some())
        {
            let candidate = slot.pending.take()?;
            return Some((*tag, slot.account.clone(), candidate));
        }
        if self.recent.len() >= RATE_CAP {
            return None;
        }
        let (tag, slot) = self.slots.iter_mut().find(|(_, slot)| {
            slot.pending.is_some()
                && slot.shown_at.is_none_or(|at| now.saturating_duration_since(at) >= COOL_DOWN)
        })?;
        let candidate = slot.pending.take()?;
        Some((*tag, slot.account.clone(), candidate))
    }

    /// `tag` was handed to the platform with `moment` at `now`: only
    /// non-call presentations count against the message rate cap.
    pub fn presented(&mut self, tag: Tag, moment: MomentId, now: Instant) {
        if let Some(slot) = self.slots.get_mut(&tag) {
            slot.delivered = true;
            slot.shown_at = Some(now);
            slot.last_moment = Some(moment);
            if slot.kind != NoticeKind::Call {
                self.recent.push_back(now);
            }
            if let Some(residue) = self.residue.get_mut(&slot.account) {
                residue.retain(|t| *t != tag);
            }
        }
    }

    /// The gate refused what `tag` held back: it is dropped, never offered
    /// again; a slot never delivered goes with it.
    pub fn refused(&mut self, tag: Tag) {
        if let Some(slot) = self.slots.get_mut(&tag) {
            slot.pending = None;
            if !slot.delivered {
                self.slots.remove(&tag);
            }
        }
    }

    /// The message `tag` presented last.
    pub fn last_moment(&self, tag: Tag) -> Option<&MomentId> {
        self.slots.get(&tag).and_then(|slot| slot.last_moment.as_ref())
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
                if slot.kind == NoticeKind::Call {
                    return Instant::now();
                }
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
        let delivered = self.remove(tags);
        (!delivered.is_empty()).then_some(Command::Withdraw(delivered))
    }

    /// Drops `tags`; the delivered ones.
    fn remove(&mut self, tags: &[Tag]) -> Vec<Tag> {
        tags.iter()
            .filter_map(|tag| self.slots.remove(tag).filter(|slot| slot.delivered).map(|_| *tag))
            .collect()
    }

    fn take(&mut self, keep: impl Fn(&Slot) -> bool) -> Vec<Command> {
        let tags: Vec<Tag> =
            self.slots.iter().filter(|(_, slot)| !keep(slot)).map(|(tag, _)| *tag).collect();
        self.forget(&tags).into_iter().collect()
    }

    /// Takes back everything of `account`, delivered, held back or reported
    /// closed, in one command.
    pub fn withdraw_account(&mut self, account: &AccountId) -> Vec<Command> {
        let tags = self.tags_of(account);
        let mut gone = self.remove(&tags);
        gone.extend(self.residue.remove(account).unwrap_or_default());
        gone.sort_unstable();
        gone.dedup();
        (!gone.is_empty()).then_some(Command::Withdraw(gone)).into_iter().collect()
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

    /// Takes back everything, also what was reported closed.
    pub fn withdraw_all(&mut self) -> Vec<Command> {
        let tags: Vec<Tag> = self.slots.keys().copied().collect();
        let mut gone = self.remove(&tags);
        gone.extend(std::mem::take(&mut self.residue).into_values().flatten());
        gone.sort_unstable();
        gone.dedup();
        (!gone.is_empty()).then_some(Command::Withdraw(gone)).into_iter().collect()
    }

    /// The platform says `tag` is gone: the slot is released, unless a newer
    /// message for it still waits, and the tag is kept as residue of its
    /// account (taken back with the account; a no-op when it is gone). A
    /// residue tag pushed out past [`MAX_LIVE`] is taken back at once, in
    /// case the report came early and it is still on screen.
    pub fn closed(&mut self, tag: Tag) -> Vec<Command> {
        let Some(slot) = self.slots.get_mut(&tag) else { return Vec::new() };
        let mut evicted = Vec::new();
        if slot.delivered {
            let residue = self.residue.entry(slot.account.clone()).or_default();
            if !residue.contains(&tag) {
                residue.push_back(tag);
            }
            while residue.len() > MAX_LIVE {
                evicted.extend(residue.pop_front());
            }
        }
        slot.delivered = false;
        if slot.pending.is_none() {
            self.slots.remove(&tag);
        }
        (!evicted.is_empty()).then_some(Command::Withdraw(evicted)).into_iter().collect()
    }

    /// The user clicked `tag`: what it opens (it is gone from the screen).
    pub fn clicked(&mut self, tag: Tag) -> Option<Activation> {
        for residue in self.residue.values_mut() {
            residue.retain(|t| *t != tag);
        }
        self.residue.retain(|_, residue| !residue.is_empty());
        let slot = self.slots.remove(&tag)?;
        Some(Activation { account: slot.account, conversation: slot.conversation })
    }

    /// The accounts that have notifications kept.
    pub fn accounts(&self) -> Vec<AccountId> {
        let accounts: BTreeSet<AccountId> =
            self.slots.values().map(|slot| slot.account.clone()).collect();
        accounts.into_iter().collect()
    }

    /// The accounts with cards the platform reported closed.
    pub fn residue_accounts(&self) -> Vec<AccountId> {
        self.residue.iter().filter(|(_, r)| !r.is_empty()).map(|(a, _)| a.clone()).collect()
    }

    /// Takes back what `account` shows for conversations `store` reports
    /// read (seen unread before and unread no more), muted or removed.
    pub fn reconcile_reads(&mut self, account: &AccountId, store: &Store) -> Vec<Command> {
        let mut gone = Vec::new();
        for (tag, slot) in &mut self.slots {
            if slot.account != *account || slot.kind == NoticeKind::Call {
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

    /// Takes back what `account` shows for incoming calls that are no longer
    /// ringing (answered, declined, missed, ended, muted, blocked or removed).
    pub fn reconcile_calls(&mut self, account: &AccountId, store: &Store) -> Vec<Command> {
        let mut gone = Vec::new();
        for (tag, slot) in &self.slots {
            if slot.account != *account || slot.kind != NoticeKind::Call {
                continue;
            }
            let moment = slot.pending.as_ref().map(|c| &c.moment).or(slot.last_moment.as_ref());
            if !moment.is_some_and(|id| incoming::describe_call(store, id).is_some()) {
                gone.push(*tag);
            }
        }
        self.forget(&gone).into_iter().collect()
    }

    /// How many notifications are kept (delivered or waiting).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether nothing is kept (closed residue aside).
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
    gate: Gate,
    store: NotificationStore,
    settings: NotificationSettings,
    ledger: Ledger,
    fresh: incoming::Freshness,
    permission: Permission,
    flush: Option<Task<()>>,
    /// The store handle the timer flush reads the current state from.
    handle: Option<WeakEntity<StoreHandle>>,
    /// The clock of the lock reports, which keeps running during sleep.
    clock: Rc<dyn Fn() -> Option<Duration>>,
    /// The sweep when the computer wakes from sleep.
    wake: Option<Subscription>,
}

impl Global for Notifications {}

impl Notifications {
    /// A service sending through `notifier` with choices kept in `store`.
    pub fn new(notifier: Box<dyn Notifier>, store: NotificationStore) -> Self {
        let settings = store.load();
        Self {
            gate: Gate::new(notifier),
            store,
            settings,
            ledger: Ledger::default(),
            fresh: incoming::Freshness::default(),
            permission: Permission::Unknown,
            flush: None,
            handle: None,
            clock: Rc::new(ramflux_desktop_sdk::clock::since_boot),
            wake: None,
        }
    }

    /// Now, on the clock of the lock reports.
    fn boot_now(&self) -> Option<Duration> {
        (self.clock)()
    }

    /// Replaces the clock of the lock reports.
    #[cfg(test)]
    fn set_clock(&mut self, clock: impl Fn() -> Option<Duration> + 'static) {
        self.clock = Rc::new(clock);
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
                Command::Withdraw(tags) => self.gate.withdraw(&tags),
            }
        }
    }

    /// Sets the preview level (not saved); a lower level takes back
    /// everything, also what waits.
    fn set_level(&mut self, level: PreviewLevel) {
        let lower = level.reveals() < self.preview().reveals();
        self.settings.preview = Some(level);
        if lower {
            let commands = self.ledger.withdraw_all();
            self.run(commands);
        }
    }
}

/// Installs the service for the application window: the platform sender,
/// the saved preview level, and the click-through to `window`.
pub fn install(window: AnyWindowHandle, shell: Entity<Shell>, cx: &mut App) {
    let (sink, events, wake) = EventSink::channel();
    let notifier = platform_notifier(sink, cx.background_executor());
    let mut service = Notifications::new(notifier, NotificationStore::default_location());
    service.handle = Some(shell.read(cx).store().downgrade());
    // A lock may have engaged during the sleep: take back at once what the
    // gate no longer allows (never shows anything).
    service.wake = Some(cx.on_system_wake(wake_sweep));
    cx.set_global(service);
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
                            let commands = service.ledger.closed(tag);
                            service.run(commands);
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
    cx.activate(true);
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

/// Offers `candidates` of `account` and presents what is due and what the
/// gate admits against `view`. Does nothing before [`install`].
pub(crate) fn offer(
    account: &AccountId,
    candidates: Vec<Candidate>,
    view: &dyn ShowView,
    cx: &mut App,
) {
    if candidates.is_empty() || !cx.has_global::<Notifications>() {
        return;
    }
    let now = cx.background_executor().now();
    cx.update_global::<Notifications, _>(|service, _| {
        offer_now(service, account, candidates, view, now);
    });
    schedule(cx);
}

/// [`offer`] at `now`.
fn offer_now(
    service: &mut Notifications,
    account: &AccountId,
    candidates: Vec<Candidate>,
    view: &dyn ShowView,
    now: Instant,
) {
    for candidate in candidates {
        let commands = service.ledger.offer(account, candidate);
        service.run(commands);
    }
    let level = service.preview();
    service.gate.present_due(&mut service.ledger, view, level, now);
}

/// The timer: takes back what is not allowed any more, then presents what
/// waited and the gate admits now.
fn flush(cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let now = cx.background_executor().now();
    let active = cx.active_window().is_some();
    cx.update_global::<Notifications, _>(|service, cx| {
        service.flush = None;
        let boot = service.boot_now();
        let handle = service.handle.as_ref().and_then(WeakEntity::upgrade);
        match &handle {
            Some(handle) => {
                flush_now(service, &HandleView::new(handle.read(cx), active, boot), now);
            }
            None => flush_now(service, &NoView, now),
        }
    });
    schedule(cx);
}

/// [`flush`] at `now` against `view`.
fn flush_now(service: &mut Notifications, view: &dyn ShowView, now: Instant) {
    sweep(service, view);
    let level = service.preview();
    service.gate.present_due(&mut service.ledger, view, level, now);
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

/// Takes back everything shown, held back or waiting for every account
/// `view` does not allow now (see [`gate::allows`]).
pub(crate) fn sweep(service: &mut Notifications, view: &dyn ShowView) {
    let mut accounts: BTreeSet<AccountId> = service.ledger.accounts().into_iter().collect();
    accounts.extend(service.ledger.residue_accounts());
    accounts.extend(service.fresh.waiting());
    for account in accounts {
        if !gate::allows(view, &account) {
            revoke(service, &account);
        }
    }
}

/// Takes back everything of `account`, delivered, held back or reported
/// closed, and drops its waiting announcements.
fn revoke(service: &mut Notifications, account: &AccountId) {
    let commands = service.ledger.withdraw_account(account);
    service.run(commands);
    service.fresh.of(account).drop_pending();
}

/// [`sweep`] against the current state of `handle` (the resume hold has just
/// started). Does nothing before [`install`].
pub(crate) fn sweep_now(handle: &StoreHandle, cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let boot = cx.global::<Notifications>().boot_now();
    let view = HandleView::new(handle, cx.active_window().is_some(), boot);
    cx.update_global::<Notifications, _>(|service, _| sweep(service, &view));
}

/// The computer woke from sleep: [`sweep`] against the current state, with
/// the clock read now. Never presents anything. Does nothing before
/// [`install`].
fn wake_sweep(cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let active = cx.active_window().is_some();
    cx.update_global::<Notifications, _>(|service, cx| {
        let boot = service.boot_now();
        let handle = service.handle.as_ref().and_then(WeakEntity::upgrade);
        match &handle {
            Some(handle) => {
                wake_sweep_now(service, &HandleView::new(handle.read(cx), active, boot))
            }
            None => wake_sweep_now(service, &NoView),
        }
    });
}

/// [`wake_sweep`] against `view`: takes back, presents nothing.
fn wake_sweep_now(service: &mut Notifications, view: &dyn ShowView) {
    sweep(service, view);
}

/// Takes back everything `accounts` show, hold back or left waiting (an
/// app lock engaged, a sign-out, a removal). Does nothing before
/// [`install`].
pub fn withdraw_accounts(accounts: &[AccountId], cx: &mut App) {
    if accounts.is_empty() || !cx.has_global::<Notifications>() {
        return;
    }
    cx.update_global::<Notifications, _>(|service, _| {
        for account in accounts {
            revoke(service, account);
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
            service.gate.finish()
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
/// everything already shown or held back. A higher level shows nothing by
/// itself: what is shown next is composed at it.
pub fn set_preview(level: PreviewLevel, cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let service = cx.global_mut::<Notifications>();
    service.set_level(level);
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
    use ramflux_desktop_core::AppLockState;

    use super::gate::testing::*;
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
        crate::i18n::set_locale(crate::i18n::locale::SOURCE);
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
    fn invite_links_are_never_exposed_in_notification_body() {
        let invite = Notice {
            text: Some("Join us: ramflux://group/join?l=secret-bearer-token-123".into()),
            ..notice(NoticeKind::Message)
        };
        for level in PreviewLevel::ALL {
            let shown = compose(&invite, level);
            assert!(!shown.body.contains("ramflux://"), "{level:?}: {shown:?}");
            assert!(!shown.body.contains("secret-bearer-token-123"), "{level:?}: {shown:?}");
            assert!(!shown.summary.contains("secret-bearer-token-123"), "{level:?}: {shown:?}");
        }
        let full = compose(&invite, PreviewLevel::SenderAndText);
        assert_eq!(full.body, tr("group.invite.dm_card_title").as_ref());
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

    fn a() -> AccountId {
        AccountId::new("acct-a")
    }

    fn b() -> AccountId {
        AccountId::new("acct-b")
    }

    fn service(level: PreviewLevel) -> (Notifications, FakeSender) {
        let fake = FakeSender::default();
        let mut service =
            Notifications::new(Box::new(fake.clone()), NotificationStore::in_memory());
        service.set_level(level);
        (service, fake)
    }

    fn withdrawn(commands: &[Command]) -> Vec<Tag> {
        commands
            .iter()
            .flat_map(|c| match c {
                Command::Withdraw(tags) => tags.clone(),
            })
            .collect()
    }

    #[test]
    fn one_conversation_stays_one_bounded_notification() {
        let t0 = Instant::now();
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderAndText);
        let first = view.say(&a(), "c1", "m0", "m0");
        offer_now(&mut service, &a(), vec![first], &view, t0);
        assert_eq!(fake.shows().iter().map(|(t, _)| *t).collect::<Vec<_>>(), vec![0]);
        // A burst inside the cool-down: nothing more is presented, one slot.
        for n in 1..200 {
            let at = t0 + Duration::from_millis(n * 10);
            let next = view.say(&a(), "c1", &format!("m{n}"), &format!("m{n}"));
            offer_now(&mut service, &a(), vec![next], &view, at);
        }
        assert_eq!(fake.shows().len(), 1);
        assert_eq!(service.ledger().len(), 1, "one notification per conversation");
        // After the cool-down the newest is shown once, in place (same tag).
        let due = service.ledger().next_due().expect("a replacement waits");
        assert_eq!(due, t0 + COOL_DOWN);
        flush_now(&mut service, &view, due);
        let shown = fake.shows();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].0, 0, "replaced in place");
        assert_eq!(shown[1].1.body, "m199", "the newest message");
        assert!(service.ledger().next_due().is_none());
        flush_now(&mut service, &view, due + COOL_DOWN);
        assert_eq!(fake.shows().len(), 2);
    }

    #[test]
    fn the_global_cap_and_the_live_cap_hold() {
        let t0 = Instant::now();
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        for n in 0..(MAX_LIVE + 10) {
            context(view.store(&a()), &format!("c{n}"), "Direct", false);
            let next = view.say(&a(), &format!("c{n}"), &format!("m{n}"), "hi");
            offer_now(&mut service, &a(), vec![next], &view, t0);
        }
        assert_eq!(fake.shows().len(), RATE_CAP, "at most the cap within the window");
        assert!(service.ledger().len() <= MAX_LIVE, "bounded: {}", service.ledger().len());
        // The rest is presented as the window moves on, still within the cap.
        flush_now(&mut service, &view, t0 + RATE_WINDOW);
        assert_eq!(fake.shows().len(), RATE_CAP * 2);
        // Past the live cap the oldest delivered one is taken back.
        let mut view = allowed();
        let (mut service, fake) = self::service(PreviewLevel::SenderOnly);
        for n in 0..=MAX_LIVE {
            let at = t0 + RATE_WINDOW * u32::try_from(n).unwrap_or(0);
            context(view.store(&a()), &format!("c{n}"), "Direct", false);
            let next = view.say(&a(), &format!("c{n}"), &format!("m{n}"), "hi");
            offer_now(&mut service, &a(), vec![next], &view, at);
        }
        assert_eq!(fake.withdrawn(), vec![0]);
        assert_eq!(service.ledger().len(), MAX_LIVE);
    }

    #[test]
    fn nothing_waits_while_the_window_is_active() {
        let t0 = Instant::now();
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let first = view.say(&a(), "c1", "m1", "a");
        offer_now(&mut service, &a(), vec![first], &view, t0);
        let second = view.say(&a(), "c1", "m2", "b");
        offer_now(&mut service, &a(), vec![second], &view, t0 + Duration::from_secs(1));
        view.active = true;
        flush_now(&mut service, &view, t0 + COOL_DOWN);
        assert_eq!(fake.shows().len(), 1);
        assert!(service.ledger().next_due().is_none());
        assert_eq!(service.ledger().len(), 1, "the delivered one stays until taken back");
    }

    #[test]
    fn withdraw_on_lock_read_sign_out_and_level_names_the_right_tags() {
        let t0 = Instant::now();
        let mut view = allowed();
        let (mut service, _fake) = service(PreviewLevel::SenderOnly);
        let step = |n: u64| t0 + Duration::from_secs(n);
        let mut say = |service: &mut Notifications, account: &AccountId, c: &str, m: &str, n| {
            let next = view.say(account, c, m, "x");
            offer_now(service, account, vec![next], &view, step(n));
        };
        say(&mut service, &a(), "c1", "a1", 0); // tag 0
        say(&mut service, &a(), "c2", "a2", 1); // tag 1
        say(&mut service, &b(), "c1", "b1", 2); // tag 2
        say(&mut service, &b(), "c3", "b3", 3); // tag 3
        let ledger = &mut service.ledger;
        // Read: only that account's conversation.
        assert_eq!(withdrawn(&ledger.withdraw_conversation(&a(), &ContextId::new("c1"))), vec![0]);
        // Lock (or sign-out): everything of that account, nothing else.
        assert_eq!(withdrawn(&ledger.withdraw_account(&b())), vec![2, 3]);
        assert_eq!(ledger.tags_of(&a()), vec![1]);
        assert!(ledger.withdraw_account(&b()).is_empty(), "nothing left to take back");
        // A waiting replacement of a locked account goes too, without a call.
        say(&mut service, &a(), "c2", "a4", 4);
        assert!(service.ledger.next_due().is_some());
        assert_eq!(withdrawn(&service.ledger.withdraw_account(&a())), vec![1]);
        assert!(service.ledger.next_due().is_none());
        // A lower level: everything.
        say(&mut service, &a(), "c9", "a9", 100);
        say(&mut service, &b(), "c9", "b9", 101);
        assert_eq!(withdrawn(&service.ledger.withdraw_all()).len(), 2);
        assert!(service.ledger.is_empty());
    }

    #[test]
    fn closed_and_clicked_release_the_slot() {
        let t0 = Instant::now();
        let mut view = allowed();
        let (mut service, _fake) = service(PreviewLevel::SenderOnly);
        let both = vec![view.say(&a(), "c1", "m1", "x"), view.say(&a(), "c2", "m2", "x")];
        offer_now(&mut service, &a(), both, &view, t0);
        let ledger = &mut service.ledger;
        ledger.closed(0);
        assert_eq!(ledger.tags_of(&a()), vec![1]);
        assert_eq!(ledger.residue_accounts(), vec![a()], "a closed card stays residue");
        let click = ledger.clicked(1).expect("known tag");
        assert_eq!(click, Activation { account: a(), conversation: Some(ContextId::new("c2")) });
        assert!(ledger.is_empty());
        assert_eq!(ledger.clicked(1), None);
        // The residue goes with its account; a clicked card leaves none.
        assert_eq!(withdrawn(&ledger.withdraw_account(&a())), vec![0]);
        assert!(ledger.residue_accounts().is_empty());
    }

    #[gpui_kit::test]
    async fn quitting_takes_everything_back_and_waits_for_the_platform(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let fake = FakeSender::default();
        let finished = fake.1.clone();
        let quitting = cx.update(|cx| {
            cx.set_global(Notifications::new(
                Box::new(fake.clone()),
                NotificationStore::in_memory(),
            ));
            set_preview(PreviewLevel::SenderOnly, cx);
            let mut view = allowed();
            let a1 = vec![view.say(&a(), "c1", "a1", "x"), view.say(&a(), "c2", "a2", "x")];
            let b1 = vec![view.say(&b(), "c1", "b1", "x")];
            // Account B locks with a card on screen: it goes at once.
            offer(&a(), a1, &view, cx);
            offer(&b(), b1, &view, cx);
            withdraw_accounts(&[b()], cx);
            // A waiting replacement of A, and an announcement waiting for its
            // row: neither survives the quit.
            let held = vec![view.say(&a(), "c1", "a3", "x")];
            offer(&a(), held, &view, cx);
            cx.update_global::<Notifications, _>(|service, _| {
                service.fresh.of(&a()).hold_for_test(&MomentId::new("m"), 9, Instant::now());
                assert_eq!(service.fresh.waiting(), vec![a()]);
            });
            quit(cx)
        });
        quitting.await;
        assert_eq!(finished.get(), 1, "the platform was asked to finish after the withdrawals");
        cx.update(|cx| {
            let service = cx.global::<Notifications>();
            assert!(service.ledger().is_empty(), "nothing is kept");
            assert!(service.flush.is_none(), "nothing waits to be presented");
            assert!(service.fresh.waiting().is_empty(), "no announcement waits");
        });
        assert_eq!(fake.withdrawn(), vec![0, 1, 2], "every card shown, of every account");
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
        cx.update(|cx| {
            cx.set_global(Notifications::new(
                Box::new(fake.clone()),
                NotificationStore::in_memory(),
            ));
            set_preview(PreviewLevel::SenderOnly, cx);
            let mut view = allowed();
            let a1 = vec![view.say(&a(), "c1", "a1", SECRET), view.say(&a(), "c2", "a2", SECRET)];
            let b1 = vec![view.say(&b(), "c1", "b1", SECRET)];
            offer(&a(), a1, &view, cx);
            offer(&b(), b1, &view, cx);
            withdraw_conversation(&a(), &ContextId::new("c2"), cx);
            withdraw_accounts(&[b()], cx);
            // Lowering the level takes back the rest.
            set_preview(PreviewLevel::Generic, cx);
            // Raising it again takes nothing back and shows nothing.
            set_preview(PreviewLevel::SenderAndText, cx);
        });
        let shows = fake.shows();
        assert_eq!(shows.iter().map(|(t, _)| *t).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(shows.iter().all(|(_, shown)| !shown.body.contains(SECRET)));
        assert_eq!(fake.withdrawals(), vec![vec![1], vec![2], vec![0]]);
    }

    #[gpui_kit::test]
    async fn nothing_reaches_the_platform_when_the_view_refuses(cx: &mut gpui_kit::TestAppContext) {
        let fake = FakeSender::default();
        let quitting = cx.update(|cx| {
            cx.set_global(Notifications::new(
                Box::new(fake.clone()),
                NotificationStore::in_memory(),
            ));
            set_preview(PreviewLevel::SenderAndText, cx);
            // Every message exists, but the daemon is not connected.
            let mut view = allowed();
            let a1 = vec![view.say(&a(), "c1", "m1", SECRET), view.say(&a(), "c2", "m2", SECRET)];
            connection(view.daemon_mut(), ramflux_desktop_core::SourceStatus::Disconnected);
            offer(&a(), a1.clone(), &view, cx);
            offer(&a(), a1.clone(), &refusing(), cx);
            // The timer flush without a store handle.
            flush(cx);
            // A store wake and the resume hold over a handle with no daemon.
            let handle = StoreHandle::new();
            let arrived = incoming::Arrivals {
                announced: [(MomentId::new("m1"), 9)].into(),
                calls: BTreeSet::new(),
            };
            incoming::wake(&handle, &[(a(), arrived)], cx);
            sweep_now(&handle, cx);
            set_preview(PreviewLevel::Generic, cx);
            set_preview(PreviewLevel::SenderAndText, cx);
            cx.update_global::<Notifications, _>(|service, _| {
                offer_now(service, &a(), a1.clone(), &view, Instant::now());
                flush_now(service, &view, Instant::now() + RATE_WINDOW);
                service.ledger.closed(0);
                assert_eq!(service.ledger.clicked(0), None);
            });
            withdraw_conversation(&a(), &ContextId::new("c1"), cx);
            withdraw_accounts(&[a(), b()], cx);
            quit(cx)
        });
        quitting.await;
        assert!(fake.shows().is_empty(), "no show: {:?}", fake.shows());
    }

    fn secs(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_secs(n)
    }

    const THREE_HOURS: Duration = Duration::from_secs(3 * 3_600);

    #[test]
    fn a_sleep_past_the_lock_timeout_shows_nothing_on_wake() {
        let mut view = allowed();
        // The window went away: the lock counts down five minutes from T0.
        view.report("acct-a", &armed_body(300_000));
        let (mut service, fake) = service(PreviewLevel::SenderAndText);
        let i0 = Instant::now();
        let first = view.say(&a(), "c1", "m1", "one");
        offer_now(&mut service, &a(), vec![first], &view, i0);
        assert_eq!(fake.shows().len(), 1, "shown before the sleep");
        view.boot = Some(T0 + Duration::from_secs(5));
        let second = view.say(&a(), "c1", "m2", SECRET);
        offer_now(&mut service, &a(), vec![second], &view, secs(i0, 5));
        assert_eq!(fake.shows().len(), 1, "held back by the cool-down");
        // The computer sleeps for three hours: the uptime clock moves ten
        // seconds, the clock that counts sleep three hours. The daemon has
        // locked the account, but nothing has been read since.
        view.boot = Some(T0 + THREE_HOURS);
        flush_now(&mut service, &view, secs(i0, 15));
        assert_eq!(fake.shows().len(), 1, "nothing is shown on wake");
        assert!(fake.shows().iter().all(|(_, s)| !s.body.contains(SECRET)));
        assert_eq!(fake.withdrawn(), vec![0], "what was shown before the sleep is taken back");
        assert!(service.ledger().tags_of(&a()).is_empty());
        // The lock screen's input is what the daemon said last.
        let daemon = view.daemon.as_ref().expect("daemon");
        assert_eq!(daemon.app_lock(&a()).map(|l| l.state), Some(AppLockState::Unlocked));
    }

    #[test]
    fn cards_shown_before_the_sleep_are_withdrawn_at_the_wake() {
        let mut view = allowed();
        view.report("acct-a", &armed_body(300_000));
        view.report("acct-b", &serde_json::json!({"enabled": false, "state": "unlocked"}));
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let i0 = Instant::now();
        let shown = vec![view.say(&a(), "c1", "m1", "x"), view.say(&a(), "c2", "m2", "x")];
        offer_now(&mut service, &a(), shown, &view, i0);
        let other = view.say(&b(), "c1", "b1", "x");
        offer_now(&mut service, &b(), vec![other], &view, i0);
        assert!(service.ledger.closed(1).is_empty(), "tag 1 is residue now");
        assert_eq!(fake.shows().len(), 3);
        fake.clear();
        // The wake event, and nothing else: no flush, no arrivals.
        view.boot = Some(T0 + THREE_HOURS);
        wake_sweep_now(&mut service, &view);
        assert_eq!(fake.withdrawals(), vec![vec![0, 1]], "all of A's in one");
        assert!(fake.shows().is_empty(), "the wake never presents");
        assert_eq!(service.ledger().tags_of(&b()), vec![2], "B has no lock counting down");
    }

    /// A and B allowed, each with a delivered card (tags 0 and 1) and a
    /// replacement held back, then the daemon's connection goes.
    fn disconnected() -> (FixedView, Notifications, FakeSender, Instant) {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderAndText);
        let i0 = Instant::now();
        let first = view.say(&a(), "c1", "m1", "x");
        offer_now(&mut service, &a(), vec![first], &view, i0);
        let other = view.say(&b(), "c1", "b1", "x");
        offer_now(&mut service, &b(), vec![other], &view, i0);
        let held = view.say(&a(), "c1", "m2", "x");
        offer_now(&mut service, &a(), vec![held], &view, secs(i0, 5));
        let held = view.say(&b(), "c1", "b2", "x");
        offer_now(&mut service, &b(), vec![held], &view, secs(i0, 5));
        assert_eq!(fake.shows().len(), 2);
        assert!(service.ledger().next_due().is_some());
        fake.clear();
        connection(view.daemon_mut(), ramflux_desktop_core::SourceStatus::Disconnected);
        (view, service, fake, i0)
    }

    /// [`disconnected`], then the store wake that applied it, the flush, and
    /// the connection back with no lock read yet.
    fn reconnected_without_a_read() -> (FixedView, Notifications, FakeSender, Instant) {
        let (mut view, mut service, fake, i0) = disconnected();
        let offers = incoming::decide(&mut service, &view, None, &[], secs(i0, 6));
        assert!(offers.is_empty());
        assert_eq!(fake.withdrawn(), vec![0, 1], "every card of A and B");
        assert_eq!(fake.withdrawals(), vec![vec![0], vec![1]], "each account in one");
        assert!(service.ledger().is_empty(), "nothing is held back either");
        flush_now(&mut service, &view, secs(i0, 15));
        assert!(fake.shows().is_empty(), "no show while disconnected");
        // What the lock screen reads is unchanged by the disconnect.
        let daemon = view.daemon.as_ref().expect("daemon");
        assert_eq!(daemon.app_lock(&a()).map(|l| l.state), Some(AppLockState::Unlocked));
        assert!(!daemon.app_locked(&a()));
        // The daemon is back, but no lock has been read on this connection.
        connection(view.daemon_mut(), ramflux_desktop_core::SourceStatus::Connected);
        let next = view.say(&a(), "c3", "m3", "x");
        offer_now(&mut service, &a(), vec![next], &view, secs(i0, 20));
        assert!(fake.shows().is_empty(), "no show before the lock is read again");
        (view, service, fake, i0)
    }

    #[test]
    fn a_daemon_disconnect_withdraws_everything_until_the_lock_is_read_again() {
        let (view, service, fake, _) = reconnected_without_a_read();
        assert!(fake.shows().is_empty());
        assert!(service.ledger().is_empty());
        assert!(!gate::allows(&view, &b()), "B is not read again either");
    }

    #[test]
    fn a_reconnect_with_the_account_still_unlocked_resumes() {
        let (mut view, mut service, fake, i0) = reconnected_without_a_read();
        view.report("acct-a", &open_body());
        let next = view.say(&a(), "c4", "m4", SECRET);
        offer_now(&mut service, &a(), vec![next], &view, secs(i0, 21));
        let shows = fake.shows();
        assert_eq!(shows.len(), 1);
        assert_eq!(shows[0].1.body, SECRET, "at the preview level in force");
        assert!(!gate::allows(&view, &b()), "B waits for its own read");
    }

    #[gpui_kit::test]
    fn the_wake_sweep_reads_the_clock_then_and_never_presents(cx: &mut gpui_kit::TestAppContext) {
        let fake = FakeSender::default();
        let clock = Rc::new(std::cell::Cell::new(Some(T0)));
        cx.update(|cx| {
            let mut service =
                Notifications::new(Box::new(fake.clone()), NotificationStore::in_memory());
            let read = clock.clone();
            service.set_clock(move || read.get());
            cx.set_global(service);
            set_preview(PreviewLevel::SenderOnly, cx);
            assert_eq!(cx.global::<Notifications>().boot_now(), Some(T0));
            clock.set(Some(T0 + THREE_HOURS));
            assert_eq!(cx.global::<Notifications>().boot_now(), Some(T0 + THREE_HOURS));
            let mut view = allowed();
            let shown = vec![view.say(&a(), "c1", "m1", "x")];
            offer(&a(), shown, &view, cx);
            // No store handle is installed: the wake allows nothing.
            wake_sweep(cx);
        });
        assert_eq!(fake.shows().len(), 1, "only the offer before the wake");
        assert_eq!(fake.withdrawals(), vec![vec![0]]);
    }

    #[test]
    fn an_evicted_residue_tag_is_withdrawn() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let i0 = Instant::now();
        let mut evictions = Vec::new();
        for n in 0..=MAX_LIVE {
            let at = i0 + RATE_WINDOW * u32::try_from(n).unwrap_or(0);
            context(view.store(&a()), &format!("c{n}"), "Direct", false);
            let next = view.say(&a(), &format!("c{n}"), &format!("m{n}"), "x");
            offer_now(&mut service, &a(), vec![next], &view, at);
            let tag = Tag::try_from(n).unwrap_or(0);
            evictions.push(service.ledger.closed(tag));
        }
        assert_eq!(fake.shows().len(), MAX_LIVE + 1);
        assert!(evictions[..MAX_LIVE].iter().all(Vec::is_empty));
        assert_eq!(evictions[MAX_LIVE], vec![Command::Withdraw(vec![0])], "the oldest residue");
        assert_eq!(service.ledger.residue.get(&a()).map(VecDeque::len), Some(MAX_LIVE));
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

    #[test]
    fn call_notice_bypasses_rate_cap_cool_down_and_max_live_eviction() {
        let mut ledger = Ledger::default();
        let t0 = Instant::now();
        let acct = a();

        // Offer a live call first (oldest slot) and present it.
        let call_cand = Candidate {
            kind: NoticeKind::Call,
            conversation: ContextId::new("c-call"),
            moment: MomentId::new("call:1"),
        };
        assert!(ledger.offer(&acct, call_cand).is_empty());
        let (call_tag, _, taken) = ledger.next_ready(t0).expect("call ready immediately");
        assert_eq!(taken.kind, NoticeKind::Call);
        ledger.presented(call_tag, taken.moment, t0);
        // Presenting a call must NOT consume the message RATE_CAP budget.
        assert!(ledger.recent.is_empty());

        // Saturate RATE_CAP with ordinary messages.
        for i in 0..RATE_CAP {
            let c = Candidate {
                kind: NoticeKind::Message,
                conversation: ContextId::new(format!("c-rate-{i}")),
                moment: MomentId::new(format!("m-rate-{i}")),
            };
            ledger.offer(&acct, c);
            let (tag, _, m) = ledger.next_ready(t0).expect("within rate cap");
            ledger.presented(tag, m.moment, t0);
        }
        // Next ordinary message is rate-capped.
        ledger.offer(
            &acct,
            Candidate {
                kind: NoticeKind::Message,
                conversation: ContextId::new("c-throttled"),
                moment: MomentId::new("m-throttled"),
            },
        );
        assert!(ledger.next_ready(t0).is_none(), "messages respect RATE_CAP");

        // Re-offering a call inside COOL_DOWN while RATE_CAP is saturated MUST still fire at once.
        let call_cand2 = Candidate {
            kind: NoticeKind::Call,
            conversation: ContextId::new("c-call"),
            moment: MomentId::new("call:2"),
        };
        ledger.offer(&acct, call_cand2);
        let (tag2, _, taken2) = ledger
            .next_ready(t0 + Duration::from_secs(1))
            .expect("call bypasses RATE_CAP & COOL_DOWN");
        assert_eq!(tag2, call_tag);
        assert_eq!(taken2.moment, MomentId::new("call:2"));
        ledger.presented(tag2, taken2.moment, t0 + Duration::from_secs(1));

        // Fill slots past MAX_LIVE: eviction must drop the oldest NON-call slot, never the live call.
        for i in 0..=MAX_LIVE {
            let c = Candidate {
                kind: NoticeKind::Message,
                conversation: ContextId::new(format!("c-fill-{i}")),
                moment: MomentId::new(format!("m-fill-{i}")),
            };
            let cmds = ledger.offer(&acct, c);
            for cmd in cmds {
                let Command::Withdraw(tags) = cmd;
                assert!(!tags.contains(&call_tag), "live call slot must never be evicted");
            }
        }
        assert!(ledger.slots.contains_key(&call_tag), "call slot survived MAX_LIVE pressure");
    }
}
