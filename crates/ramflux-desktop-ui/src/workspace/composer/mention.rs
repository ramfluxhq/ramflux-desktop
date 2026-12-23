// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Inline `@` mention autocomplete for MLS group composers.
//!
//! Pure token detection, live member/agent filtering, inline `@DisplayName `
//! span replacement, draft/mention anchor synchronization, and floating
//! popover rendering anchored directly above the composer input bar.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Role, SharedString, WeakEntity, div, px};
use ramflux_desktop_core::Store;
use ramflux_desktop_core::mls_group::MlsRole;
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::generated::catalog::AvatarKind;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::Composer;
use crate::i18n::{self, tr};
use crate::workspace::mls_group;

/// Maximum height of the floating mention list (~5 rows at 44 px + padding).
const POPOVER_MAX_HEIGHT_PX: f32 = 232.0;
/// Row height in design pixels.
const ROW_HEIGHT_PX: f32 = 44.0;
/// Compact avatar edge in design pixels.
const AVATAR_PX: f32 = 28.0;
/// Maximum display name length inserted inline.
const MAX_INSERT_NAME_CHARS: usize = 64;

/// Active `@query` span immediately before the composer cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionSpan {
    /// UTF-8 byte offset of the triggering `@`.
    pub at_byte: usize,
    /// UTF-8 byte offset of the cursor (end of the active `@query`).
    pub cursor_byte: usize,
    /// Substring strictly between `@` and the cursor (contains no whitespace).
    pub query: String,
}

/// One eligible member or AI agent shown in the inline `@` autocomplete list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionCandidate {
    /// Stable member anchor emitted in `group.send(mentions=[...])`.
    pub anchor: String,
    /// Bidi-isolated display label shown in the popover row.
    pub display_label: SharedString,
    /// Plain sanitized name inserted inline as `@<insert_name> `.
    pub insert_name: String,
    /// Member role in the group.
    pub role: MlsRole,
    /// Whether the member is a verified AI agent (`ai_flag || store.mls_is_ai`).
    pub ai: bool,
    /// Initial character shown in the compact avatar.
    pub initial: SharedString,
}

/// View-local state for the inline `@` mention autocomplete popover.
#[derive(Debug, Clone, Default)]
pub struct MentionState {
    /// Current highlighted row index inside the filtered candidates.
    pub selected_index: usize,
    /// Byte offset of an `@` token explicitly dismissed via `Escape`.
    /// Cleared once the cursor leaves that token or text changes away from it.
    pub dismissed_at: Option<usize>,
    /// Last active `(at_byte, query)` used to reset selection on query change.
    pub last_token: Option<(usize, String)>,
    /// Group id for which initial `group.members` was already requested on `@`.
    pub members_requested_for: Option<String>,
}

impl MentionState {
    /// Resets transient popover state (group switch, draft switch, send).
    pub fn reset(&mut self) {
        self.selected_index = 0;
        self.dismissed_at = None;
        self.last_token = None;
        self.members_requested_for = None;
    }
}

/// Inspects `text` up to UTF-8 byte offset `cursor` and returns the active
/// `@query` span if and only if:
/// - there is an `@` strictly before `cursor` with no whitespace or newline
///   between `@` and `cursor`, AND
/// - that `@` is at byte index `0` OR immediately preceded by whitespace
///   (including newline).
///
/// Negative controls such as `user@example.com` and `@@` return `None`.
pub fn active_mention_token(text: &str, cursor: usize) -> Option<MentionSpan> {
    let mut end = cursor.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = &text[..end];
    for (idx, ch) in before.char_indices().rev() {
        if ch.is_whitespace() {
            return None;
        }
        if ch == '@' {
            let valid_boundary =
                idx == 0 || before[..idx].chars().next_back().is_some_and(char::is_whitespace);
            if !valid_boundary {
                return None;
            }
            return Some(MentionSpan {
                at_byte: idx,
                cursor_byte: end,
                query: before[idx + 1..end].to_owned(),
            });
        }
    }
    None
}

/// Plain sanitized display name inserted inline (`@<name> `), never raw
/// anchor when a display name exists, stripped of directional/control chars
/// and newlines.
fn sanitize_insert_name(display: Option<&str>) -> String {
    let cleaned = display
        .map(|raw| {
            let stripped = i18n::bidi::strip_controls(raw);
            stripped
                .chars()
                .map(|c| if c.is_control() || c == '\n' || c == '\r' { ' ' } else { c })
                .collect::<String>()
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty());
    let name = cleaned.unwrap_or_else(|| tr("group.member.unnamed").to_string());
    if name.chars().count() > MAX_INSERT_NAME_CHARS {
        let cut: String = name.chars().take(MAX_INSERT_NAME_CHARS).collect();
        format!("{cut}\u{2026}")
    } else {
        name
    }
}

/// Filters non-self members of `group_id` case-insensitively against `query`.
///
/// - Empty `query` (`@`) returns all eligible non-self members (humans and AI).
/// - Non-empty `query` matches display name (substring, prefix ranked first)
///   and falls back to anchor prefix.
pub fn filter_candidates(store: &Store, group_id: &str, query: &str) -> Vec<MentionCandidate> {
    let Some(pages) = store.mls_members(group_id) else {
        return Vec::new();
    };
    let my_anchor = store.mls_my_anchor();
    let q_lower = query.to_lowercase();
    let mut ranked: Vec<(u8, String, MentionCandidate)> = Vec::new();
    for row in pages.rows.values() {
        if row.is_me || my_anchor == Some(row.anchor.as_str()) {
            continue;
        }
        let insert_name = sanitize_insert_name(row.display.as_deref());
        let name_lower = insert_name.to_lowercase();
        let anchor_lower = row.anchor.to_lowercase();
        let tier = if q_lower.is_empty() || name_lower.starts_with(&q_lower) {
            0
        } else if name_lower.contains(&q_lower) {
            1
        } else if anchor_lower.starts_with(&q_lower) {
            2
        } else {
            continue;
        };
        let ai = row.ai_flag || store.mls_is_ai(group_id, &row.anchor);
        let display_label = mls_group::name_text(row.display.as_deref(), false);
        let initial = ramflux_desktop_navigation::row::initial(&insert_name);
        ranked.push((
            tier,
            name_lower,
            MentionCandidate {
                anchor: row.anchor.clone(),
                display_label,
                insert_name,
                role: row.role.clone(),
                ai,
                initial,
            },
        ));
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.anchor.cmp(&b.2.anchor))
    });
    ranked.into_iter().map(|(_, _, candidate)| candidate).collect()
}

/// Replaces ONLY `span.at_byte..span.cursor_byte` in `text` with
/// `@<insert_name> ` (trailing ASCII space) and returns `(new_text, new_cursor_byte)`.
pub fn replace_mention_span(text: &str, span: &MentionSpan, insert_name: &str) -> (String, usize) {
    let start = span.at_byte.min(text.len());
    let end = span.cursor_byte.min(text.len()).max(start);
    let replacement = format!("@{insert_name} ");
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(&replacement);
    let new_cursor = out.len();
    out.push_str(&text[end..]);
    (out, new_cursor)
}

/// Returns whether `text` still contains `@<insert_name>` at a valid mention
/// boundary (start of text or preceded by whitespace, followed by end of text,
/// whitespace, or punctuation).
pub fn text_contains_mention(text: &str, insert_name: &str) -> bool {
    if insert_name.is_empty() {
        return false;
    }
    let needle = format!("@{insert_name}");
    text.match_indices(&needle).any(|(at, _)| {
        let before_ok = at == 0 || text[..at].chars().next_back().is_some_and(char::is_whitespace);
        let after_at = at + needle.len();
        let after_ok = after_at == text.len()
            || text[after_at..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || c.is_ascii_punctuation());
        before_ok && after_ok
    })
}

/// Filters `picks` down to those whose `@<name>` still appears in `text`.
pub fn prune_mentions_for_text(picks: Vec<(String, String)>, text: &str) -> Vec<(String, String)> {
    picks.into_iter().filter(|(_, name)| text_contains_mention(text, name)).collect()
}

fn role_label(role: &MlsRole) -> Option<SharedString> {
    match role {
        MlsRole::Owner => Some(tr("role.owner")),
        MlsRole::Admin => Some(tr("role.admin")),
        MlsRole::Member | MlsRole::Unknown(_) => None,
    }
}

/// Renders the Telegram-style inline floating `@` autocomplete popover anchored
/// directly above the composer input bar.
pub fn render_popover(
    composer: &WeakEntity<Composer>,
    candidates: &[MentionCandidate],
    selected_index: usize,
    cx: &App,
) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let hover_bg = cx.theme().secondary_hover;
    let border_color = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let active_ix = selected_index.min(candidates.len().saturating_sub(1));

    let rows = candidates.iter().enumerate().map(|(ix, candidate)| {
        let selected = ix == active_ix;
        let anchor = candidate.anchor.clone();
        let insert_name = candidate.insert_name.clone();
        let composer = composer.clone();
        let avatar_kind = if candidate.ai { AvatarKind::Agent } else { AvatarKind::Person };
        let role = role_label(&candidate.role);
        let aria = if candidate.ai {
            i18n::join(
                &candidate.display_label,
                &i18n::peer_kind(ramflux_desktop_core::PeerKind::HeadlessAi),
            )
        } else {
            candidate.display_label.clone()
        };
        h_flex()
            .id(SharedString::from(format!("composer-mention-item-{anchor}")))
            .test_support()
            .role(Role::ListItem)
            .aria_label(aria)
            .w_full()
            .h(px(ROW_HEIGHT_PX))
            .px(space(2.))
            .gap(space(2.))
            .items_center()
            .rounded(px(palette.radius_sm))
            .cursor_pointer()
            .bg(if selected { palette.selected } else { cx.theme().transparent })
            .hover(move |s| s.bg(if selected { palette.selected } else { hover_bg }))
            .on_click(move |_, window, cx| {
                let anchor = anchor.clone();
                let insert_name = insert_name.clone();
                composer
                    .update(cx, |c, cx| c.select_mention(&anchor, &insert_name, window, cx))
                    .ok();
            })
            .child(crate::avatar::avatar_sized_with_image(
                candidate.initial.clone(),
                avatar_kind,
                None,
                AVATAR_PX,
                palette,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(text_secondary())
                    .text_color(palette.text)
                    .child(candidate.display_label.clone()),
            )
            .children(candidate.ai.then(|| {
                crate::identity::ai_mark(
                    SharedString::from(format!("composer-mention-ai-{ix}")),
                    cx,
                )
            }))
            .children(role.map(|label| {
                div().flex_none().text_size(text_caption()).text_color(muted).child(label)
            }))
    });

    div()
        .id("composer-mention-popover")
        .test_support()
        .role(Role::List)
        .aria_label(tr("group.members.mention"))
        .w_full()
        .max_h(px(POPOVER_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .p(space(1.))
        .rounded(px(palette.radius_md))
        .bg(cx.theme().popover)
        .border_1()
        .border_color(border_color)
        .shadow_md()
        .child(v_flex().w_full().gap(px(2.0)).children(rows))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::mls_group::{MemberRow, MlsRole};
    use ramflux_desktop_core::{DomainEvent, EventEnvelope, Store, Timestamp};

    use super::*;

    fn store_with_members() -> Store {
        let mut store = Store::new();
        let rows = vec![
            MemberRow {
                anchor: "anc-me".to_owned(),
                display: Some("Me".to_owned()),
                role: MlsRole::Owner,
                ai_flag: false,
                devices: 1,
                is_me: true,
            },
            MemberRow {
                anchor: "anc-alice".to_owned(),
                display: Some("Alice".to_owned()),
                role: MlsRole::Admin,
                ai_flag: false,
                devices: 1,
                is_me: false,
            },
            MemberRow {
                anchor: "anc-orbit".to_owned(),
                display: Some("Orbit Bot".to_owned()),
                role: MlsRole::Member,
                ai_flag: true,
                devices: 1,
                is_me: false,
            },
            MemberRow {
                anchor: "anc-bob".to_owned(),
                display: Some("Bob".to_owned()),
                role: MlsRole::Member,
                ai_flag: false,
                devices: 2,
                is_me: false,
            },
        ];
        store
            .apply(&EventEnvelope::new(
                1,
                Timestamp(10),
                DomainEvent::MlsMembersPage {
                    group_id: "g-1".to_owned(),
                    rows,
                    cursor: None,
                    failed: None,
                },
            ))
            .expect("apply members");
        store
    }

    #[test]
    fn active_token_triggers_at_start_or_whitespace_and_rejects_emails_and_spaces() {
        // Positive controls.
        assert_eq!(
            active_mention_token("@", 1),
            Some(MentionSpan { at_byte: 0, cursor_byte: 1, query: String::new() })
        );
        assert_eq!(
            active_mention_token("@orb", 4),
            Some(MentionSpan { at_byte: 0, cursor_byte: 4, query: "orb".to_owned() })
        );
        assert_eq!(
            active_mention_token("hello @Al", 9),
            Some(MentionSpan { at_byte: 6, cursor_byte: 9, query: "Al".to_owned() })
        );
        assert_eq!(
            active_mention_token("line1\n@bob", 10),
            Some(MentionSpan { at_byte: 6, cursor_byte: 10, query: "bob".to_owned() })
        );
        // Mid-text cursor inside an `@query`.
        assert_eq!(
            active_mention_token("hi @or there", 6),
            Some(MentionSpan { at_byte: 3, cursor_byte: 6, query: "or".to_owned() })
        );
        // Multibyte UTF-8 before and inside query.
        let utf8 = "\u{4F60}\u{597D} @\u{5C0F}\u{660E}";
        assert_eq!(
            active_mention_token(utf8, utf8.len()),
            Some(MentionSpan {
                at_byte: 7,
                cursor_byte: utf8.len(),
                query: "\u{5C0F}\u{660E}".to_owned(),
            })
        );

        // Negative controls.
        assert_eq!(active_mention_token("user@example.com", 16), None);
        assert_eq!(active_mention_token("user@ex", 7), None);
        assert_eq!(active_mention_token("@@", 2), None);
        assert_eq!(active_mention_token("@orb ", 5), None);
        assert_eq!(active_mention_token("@orb\n", 5), None);
        assert_eq!(active_mention_token("hello", 5), None);
        assert_eq!(active_mention_token("", 0), None);
        // Cursor moved before `@`.
        assert_eq!(active_mention_token("hi @orb", 2), None);
    }

    #[test]
    fn filter_candidates_excludes_self_matches_case_insensitively_and_hides_zero_matches() {
        let store = store_with_members();
        // Empty query shows all non-self members (humans + AI).
        let all = filter_candidates(&store, "g-1", "");
        let anchors: Vec<&str> = all.iter().map(|c| c.anchor.as_str()).collect();
        assert_eq!(anchors, vec!["anc-alice", "anc-bob", "anc-orbit"]);
        assert!(!anchors.contains(&"anc-me"), "self must never appear");
        assert!(all.iter().find(|c| c.anchor == "anc-orbit").is_some_and(|c| c.ai));

        // Case-insensitive display filter.
        let orbit = filter_candidates(&store, "g-1", "ORB");
        assert_eq!(orbit.len(), 1);
        assert_eq!(orbit[0].anchor, "anc-orbit");

        // Anchor prefix fallback when query is non-empty.
        let by_anchor = filter_candidates(&store, "g-1", "anc-b");
        assert_eq!(by_anchor.len(), 1);
        assert_eq!(by_anchor[0].anchor, "anc-bob");

        // Negative control: non-matching query returns empty (hides popover).
        assert!(filter_candidates(&store, "g-1", "zzzz").is_empty());
    }

    #[test]
    fn replace_span_and_prune_mentions_stay_synchronized_with_text() {
        let text = "Hey @or please check";
        let span = active_mention_token(text, 7).expect("span");
        let (next, cursor) = replace_mention_span(text, &span, "Orbit Bot");
        assert_eq!(next, "Hey @Orbit Bot  please check");
        assert_eq!(cursor, "Hey @Orbit Bot ".len());
        assert_eq!(&next[..cursor], "Hey @Orbit Bot ");

        let picks = vec![
            ("anc-orbit".to_owned(), "Orbit Bot".to_owned()),
            ("anc-alice".to_owned(), "Alice".to_owned()),
        ];
        let kept = prune_mentions_for_text(picks.clone(), "Hey @Orbit Bot check this");
        assert_eq!(kept, vec![("anc-orbit".to_owned(), "Orbit Bot".to_owned())]);
        // Negative control: deleting `@Orbit Bot` removes it from mentions.
        assert!(prune_mentions_for_text(picks, "Hey please check").is_empty());
    }
}
