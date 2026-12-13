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
//!   mention strip.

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
use ramflux_desktop_core::mls_group::{
    self as mls, AdminFailure, Author, MemberRow, PrivacyDelay, Quota,
};
use ramflux_desktop_core::{Store, Timestamp};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption};

use crate::app::StoreHandle;
use crate::i18n::{self, tr};

pub use chrome::MentionPick;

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

/// The mentions picked for `group_id`, in the order picked. They live in
/// the account's store, so a lock, a removal or an account switch never
/// shows or sends another account's picks.
pub fn picked_mentions(store: &Store, group_id: &str) -> Vec<(String, MentionPick)> {
    store
        .mls_mentions(group_id)
        .into_iter()
        .map(|(anchor, name)| (anchor, MentionPick { name: name.into() }))
        .collect()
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

/// A group name from the SDK, cut for display (S10) and isolated.
pub fn group_name(name: &str) -> SharedString {
    i18n::bidi::isolate(&display_name(name)).into()
}

/// A time in the locale's date and time pattern.
pub fn when(at: Timestamp) -> String {
    i18n::format::date_time(at)
}

/// Whether a quota is shown: on the first day, or when what is left is a
/// fifth of the limit or less (at least one). Showing it changes nothing.
pub fn quota_due(quota: &Quota) -> bool {
    quota.first_day || quota.remaining <= (quota.limit / 5).max(1)
}

/// The line of the post quota (the composer area).
pub fn post_quota_text(quota: &Quota) -> SharedString {
    let args = [("left", quota.remaining.to_string()), ("limit", quota.limit.to_string())];
    let args = [(args[0].0, args[0].1.as_str()), (args[1].0, args[1].1.as_str())];
    i18n::tr_args(
        if quota.first_day { "group.quota.post_first_day" } else { "group.quota.post" },
        &args,
    )
}

/// The line of the commit quota (the group info).
pub fn commit_quota_text(quota: &Quota) -> SharedString {
    let left = quota.remaining.to_string();
    let limit = quota.limit.to_string();
    i18n::tr_args("group.quota.commit", &[("left", &left), ("limit", &limit)])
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
