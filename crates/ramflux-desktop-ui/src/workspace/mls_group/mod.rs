// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The MLS groups on the desktop (MLS GUI batch M2): the list, creating a
//! group, invites, joining with a link, members, group info and the
//! conversation chrome.
//!
//! Every view reads the account's store and asks through UI events; the
//! store holds the join owner, the send owner and the timelines, so closing
//! a sheet never loses an outcome (S4). Nothing here sends anything by
//! itself: each call is one explicit tap (S3), and a post that was not sent
//! is sent again only by its Retry.
//!
//! - [`section`]: the group list (the Groups route while on the mock).
//! - [`create`]: the new group dialog.
//! - [`join`]: the join sheet.
//! - [`invite`]: the invite panel.
//! - [`members`]: the member list.
//! - [`info`]: the group info panel.
//! - [`confirm`]: the confirmation of revoking, deleting and leaving.
//! - [`chrome`]: the conversation header, the read-only banner and the
//!   privacy-delay strip.

pub mod banners;
pub mod bans;
pub mod chrome;
pub mod confirm;
pub mod create;
pub mod info;
pub mod invite;
pub mod join;
pub mod members;
pub mod requests;
pub mod section;
pub mod settings;

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Entity, Role, SharedString, div};
use ramflux_desktop_core::Timestamp;
use ramflux_desktop_core::mls_group::{self as mls, AdminFailure, Author, MemberRow, PrivacyDelay};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption};

use crate::app::StoreHandle;
use crate::i18n::{self, tr};

/// Freshness window for deduplicating rapid repeated MLS group metadata and
/// sub-panel fetches while no MLS mutation has occurred for the group.
pub const MLS_FETCH_FRESHNESS: std::time::Duration = std::time::Duration::from_secs(20);

/// Kind of MLS panel metadata read tracked by [`MlsFetchCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MlsFetchKind {
    /// `group.info`
    Info,
    /// `group.requests.list` (first page)
    Requests,
    /// `group.avatar.get`
    Avatar,
    /// `group.members` (first page)
    Members,
    /// `group.invite.list`
    Invites,
    /// `group.bans.list` (first page)
    Bans,
}

#[derive(Debug, Clone, Copy)]
struct MlsFetchEntry {
    fetched_at: std::time::Instant,
    mutation_gen: u64,
}

/// Workspace-shared freshness tracker for MLS group info and admin panels.
///
/// Scoped to `(active_account, mls_epoch)` and invalidated immediately on
/// account/epoch switches, MLS domain mutations (`Store::mls_mutation_gen`),
/// explicit user `Refresh` clicks, or [`MLS_FETCH_FRESHNESS`] expiry.
#[derive(Debug, Default)]
pub struct MlsFetchCache {
    scope: (Option<ramflux_desktop_core::AccountId>, u64),
    entries: std::collections::BTreeMap<(MlsFetchKind, String), MlsFetchEntry>,
}

/// Shared handle to the workspace's [`MlsFetchCache`] (UI thread only).
pub type SharedMlsFetchCache = std::rc::Rc<std::cell::RefCell<MlsFetchCache>>;

impl MlsFetchCache {
    /// Creates a new shared cache for `scope`.
    pub fn shared(scope: (Option<ramflux_desktop_core::AccountId>, u64)) -> SharedMlsFetchCache {
        std::rc::Rc::new(std::cell::RefCell::new(Self {
            scope,
            entries: std::collections::BTreeMap::new(),
        }))
    }

    /// Clears cached timestamps if the active account or MLS epoch changed.
    pub fn sync_scope(&mut self, scope: (Option<ramflux_desktop_core::AccountId>, u64)) {
        if self.scope != scope {
            self.scope = scope;
            self.entries.clear();
        }
    }

    /// Invalidates all cached read timestamps for `group_id`.
    pub fn invalidate_group(&mut self, group_id: &str) {
        self.entries.retain(|(_, group), _| group != group_id);
    }

    /// Returns whether `(kind, group_id)` should fire a read at `now` given
    /// the group's current `mutation_gen`.
    pub fn should_fetch(
        &self,
        kind: MlsFetchKind,
        group_id: &str,
        now: std::time::Instant,
        mutation_gen: u64,
    ) -> bool {
        match self.entries.get(&(kind, group_id.to_owned())) {
            Some(entry) => {
                entry.mutation_gen != mutation_gen
                    || now.saturating_duration_since(entry.fetched_at) >= MLS_FETCH_FRESHNESS
            }
            None => true,
        }
    }

    /// Records that `(kind, group_id)` was fetched at `(now, mutation_gen)`.
    pub fn mark_fetched(
        &mut self,
        kind: MlsFetchKind,
        group_id: &str,
        now: std::time::Instant,
        mutation_gen: u64,
    ) {
        self.entries
            .insert((kind, group_id.to_owned()), MlsFetchEntry { fetched_at: now, mutation_gen });
    }

    /// Checks [`Self::should_fetch`] and records the fetch when due.
    pub fn should_fetch_and_mark(
        &mut self,
        kind: MlsFetchKind,
        group_id: &str,
        now: std::time::Instant,
        mutation_gen: u64,
    ) -> bool {
        if self.should_fetch(kind, group_id, now, mutation_gen) {
            self.mark_fetched(kind, group_id, now, mutation_gen);
            true
        } else {
            false
        }
    }
}

/// Navigation actions emitted by an MLS group inspector view to its single
/// right-side drawer host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorNav {
    /// Step back to the previous panel in the inspector stack (or close at root).
    Back,
    /// Close the entire inspector drawer.
    Close,
}

/// Emitted when the MLS confirmation modal closes so the workspace can return
/// keyboard focus to an open inspector panel behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmClosed;

/// Initial character of a group name, or empty when unnamed so
/// [`crate::avatar`] renders the group glyph instead of `?`.
pub fn group_initial(name: &str) -> SharedString {
    if ramflux_desktop_navigation::row::list_text(name).is_empty() {
        SharedString::default()
    } else {
        ramflux_desktop_navigation::row::initial(name)
    }
}

/// A name as shown: "You", the display name (bidi-isolated), or "Member".
pub fn name_text(display: Option<&str>, is_me: bool) -> SharedString {
    if is_me {
        tr("group.members.you")
    } else {
        match display.filter(|d| !d.is_empty()) {
            Some(name) => i18n::bidi::isolate(&display_name(name)).into(),
            None => tr("group.member.unnamed"),
        }
    }
}

/// A display name from another client: long names are cut (S10).
fn display_name(name: &str) -> String {
    const LIMIT: usize = 64;
    if name.chars().count() > LIMIT {
        let cut: String = name.chars().take(LIMIT).collect();
        format!("{cut}\u{2026}")
    } else {
        name.to_owned()
    }
}

/// The name of an author.
pub fn author_name(author: &Author) -> SharedString {
    name_text(author.display.as_deref(), author.is_me)
}

/// The name of a member row.
pub fn member_name(row: &MemberRow) -> SharedString {
    name_text(row.display.as_deref(), row.is_me)
}

/// A group name from the SDK, cut for display (S10) and isolated; blank names
/// fall back to the localized "Unnamed group" label.
pub fn group_name(name: &str) -> SharedString {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return tr("group.unnamed");
    }
    i18n::bidi::isolate(&display_name(trimmed)).into()
}

/// A time in the locale's date and time pattern.
pub fn when(at: Timestamp) -> String {
    i18n::format::date_time(at)
}

/// When a post sent now goes out, while that is after `now` (the privacy
/// delay with a time in the future); a time in the past reads as no time.
pub fn privacy_eta(delay: &PrivacyDelay, now: Timestamp) -> Option<Timestamp> {
    match delay {
        PrivacyDelay::Waiting(at) if at.0 > now.0 => Some(*at),
        _ => None,
    }
}

/// Whether the privacy delay is armed (a time in the past counts as armed).
pub fn privacy_armed(delay: &PrivacyDelay) -> bool {
    !matches!(delay, PrivacyDelay::None)
}

/// A wait as the join and rate texts show it: minutes under an hour, else
/// hours (at least one of the unit).
pub fn wait_text(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60).max(1);
    if minutes < 60 {
        i18n::tr_args("format.duration.minutes", &[("count", &minutes.to_string())]).to_string()
    } else {
        let hours = minutes.div_ceil(60);
        i18n::tr_args("format.duration.hours", &[("count", &hours.to_string())]).to_string()
    }
}

/// The text of an admin refusal. A `paced` refusal with a time reads nothing
/// here (the live line with the time shows it while it holds); one without a
/// time reads the time-less text.
pub fn failure_text(failure: &AdminFailure) -> Option<SharedString> {
    if failure.code == "paced" {
        return failure.retry_at.is_none().then(|| tr("group.error.paced_later"));
    }
    Some(tr(mls::error_key(&failure.code)))
}

/// What a refusal notice says.
pub struct Notice {
    /// The text.
    pub text: SharedString,
    /// An outcome that is news, not an error of the user's action.
    pub neutral: bool,
    /// The refusal's `seq` (Close closes this refusal's notice only).
    pub seq: u64,
}

/// A refusal notice with Close, independent of the control that acted: it
/// stays until it is closed or the next action starts. Closing calls
/// nothing. A refusal reads in the warning tone with its icon, as the undo
/// refusal under the banners does; news reads neutral.
pub fn failure_notice(
    id: &'static str,
    notice: Notice,
    handle: Entity<StoreHandle>,
    group: &str,
    cx: &App,
) -> AnyElement {
    let Notice { text, neutral, seq } = notice;
    let color = if neutral {
        cx.theme().muted_foreground
    } else {
        crate::tone::text(cx.theme().warning, cx)
    };
    let group = group.to_owned();
    h_flex()
        .id(id)
        .test_support()
        .w_full()
        .items_center()
        .gap(space(2.))
        .children((!neutral).then(|| {
            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::TriangleAlert)
                .xsmall()
                .text_color(color)
        }))
        .child(
            v_flex().flex_1().min_w_0().child(
                div()
                    .id(SharedString::from(format!("{id}-text")))
                    .role(if neutral { Role::Status } else { Role::Alert })
                    .text_size(text_caption())
                    .text_color(color)
                    .child(text),
            ),
        )
        .child(
            Button::new(SharedString::from(format!("{id}-close")))
                .design_quiet(cx)
                .design_label(tr("common.close"))
                .on_click(move |_, _, cx| {
                    handle.read(cx).store().mls_dismiss_admin_failure(&group, seq);
                    cx.refresh_windows();
                }),
        )
        .into_any_element()
}

/// Whether `c` is written without spaces between words (Han, kana and CJK
/// punctuation; Hangul is not: Korean spaces its words).
fn spaceless(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{303f}'
        | '\u{3040}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ffef}')
}

/// Drops the template space between two words of a script written without
/// spaces, so an inserted Chinese or Japanese name (or the pronoun "you" in
/// those languages) does not stand apart from the verb. Bidi isolation marks
/// around a name are looked through. Text without such words is unchanged.
pub fn tidy(text: SharedString) -> SharedString {
    let marks = |c: char| matches!(c, '\u{2066}'..='\u{2069}');
    let chars: Vec<char> = text.chars().collect();
    if !chars.iter().copied().any(spaceless) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for (ix, c) in chars.iter().copied().enumerate() {
        if c == ' ' {
            let before = chars[..ix].iter().rev().copied().find(|c| !marks(*c));
            let after = chars[ix + 1..].iter().copied().find(|c| !marks(*c));
            if before.is_some_and(spaceless) && after.is_some_and(spaceless) {
                continue;
            }
        }
        out.push(c);
    }
    out.into()
}

#[cfg(test)]
mod tests {
    use super::tidy;

    #[test]
    fn tidy_drops_spaces_only_between_spaceless_words() {
        // "you undid", "allow this-member join Design", a CJK name in isolation
        // marks, a Latin name, English, and Korean (which keeps its spaces).
        assert_eq!(tidy("\u{4f60} \u{64a4}".into()).as_ref(), "\u{4f60}\u{64a4}");
        assert_eq!(
            tidy("\u{5141} \u{6b64} \u{52a0} Design\u{ff1f}".into()).as_ref(),
            "\u{5141}\u{6b64}\u{52a0} Design\u{ff1f}"
        );
        assert_eq!(
            tidy("\u{2068}\u{5f20}\u{2069} \u{52a0}".into()).as_ref(),
            "\u{2068}\u{5f20}\u{2069}\u{52a0}"
        );
        assert_eq!(tidy("Ana \u{52a0}".into()).as_ref(), "Ana \u{52a0}");
        assert_eq!(tidy("You were removed".into()).as_ref(), "You were removed");
        assert_eq!(tidy("\u{c544} \u{b098}".into()).as_ref(), "\u{c544} \u{b098}");
    }
}
