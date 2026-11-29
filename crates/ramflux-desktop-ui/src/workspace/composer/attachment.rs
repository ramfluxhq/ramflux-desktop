// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The files staged in the composer: chosen, checked, then sent.
//!
//! Files chosen in the native picker are checked at once against the most
//! the desktop sends ([`ramflux_desktop_sdk::ATTACHMENT_LIMIT`]). Pictures
//! and videos (up to 16) are staged together as one album, shown as a row
//! of tiles; any other file goes alone (a file and pictures are not mixed).
//! What fits waits in the composer until Send; removing it there cancels it
//! (nothing was sent). On Send a file travels as
//! [`ramflux_desktop_core::UiEventKind::AttachFile`] (before the text), an
//! album as [`ramflux_desktop_core::UiEventKind::AttachMedia`] with the text
//! as its caption, through the conversation's sink; from then on progress
//! shows on the message in the conversation. A refusal before anything was
//! sent (a file changed or cannot be read) comes back as a failed
//! `object.send` and is shown here. All of this is view-local state.

use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use std::path::Path;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Role, SharedString, div};
use ramflux_desktop_core::{Direction, MediaKind, Store, methods};
use ramflux_desktop_navigation::direction::h_flex;

use crate::i18n::{self, tr, tr_args};

/// The staged file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staged {
    /// Fits; waits for Send.
    Ready {
        /// Local path.
        path: String,
        /// File name.
        name: String,
        /// Size in bytes.
        size: u64,
    },
    /// Larger than the desktop sends; never sent.
    TooLarge {
        /// File name.
        name: String,
        /// Size in bytes.
        size: u64,
    },
    /// The file could not be read.
    Unreadable {
        /// File name.
        name: String,
        /// Why.
        reason: String,
    },
    /// Sent; a refusal recorded after `since` failures is shown, and the
    /// chip leaves once an outbound object with this name is added (its
    /// message shows the rest).
    Sent {
        /// File name.
        name: String,
        /// The store's failure count when it was sent.
        since: u64,
        /// Outbound objects with this name when it was sent.
        listed: usize,
    },
    /// Refused before anything was sent.
    Failed {
        /// File name.
        name: String,
        /// Translated reason.
        reason: SharedString,
    },
    /// Pictures and videos to go as one message; waits for Send.
    Album {
        /// The items, in the order chosen.
        items: Vec<AlbumItem>,
    },
    /// A file and pictures, or several files: never sent together.
    Mixed,
    /// More pictures and videos than one message carries.
    TooMany {
        /// How many were chosen.
        count: usize,
    },
}

/// One picture or video of a staged album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumItem {
    /// Local path.
    pub path: String,
    /// File name.
    pub name: String,
    /// Size in bytes.
    pub size: u64,
    /// What it is.
    pub kind: MediaKind,
}

/// The most pictures and videos in one message.
pub const ALBUM_LIMIT: usize = ramflux_desktop_sdk::importer::ALBUM_LIMIT;

impl Staged {
    /// Checks the file at `path`.
    pub fn check(path: &str) -> Self {
        let name = Path::new(path)
            .file_name()
            .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned());
        match std::fs::metadata(path) {
            Ok(meta) if !meta.is_file() => {
                Self::Unreadable { name, reason: tr("composer.attach.not_a_file").to_string() }
            }
            Ok(meta) if meta.len() > ramflux_desktop_sdk::ATTACHMENT_LIMIT => {
                Self::TooLarge { name, size: meta.len() }
            }
            Ok(meta) => Self::Ready { path: path.to_owned(), name, size: meta.len() },
            Err(error) => Self::Unreadable { name, reason: error.to_string() },
        }
    }

    /// Checks the files the picker returned: pictures and videos (all of
    /// them) become one album; one other file is checked as a file.
    pub fn check_all(paths: &[String]) -> Self {
        let kinds: Vec<Option<MediaKind>> = paths
            .iter()
            .map(|path| {
                ramflux_desktop_sdk::importer::sniff(Path::new(path))
                    .ok()
                    .map(|sniffed| sniffed.kind)
                    .filter(|kind| *kind != MediaKind::File)
            })
            .collect();
        let all_media = !kinds.is_empty() && kinds.iter().all(Option::is_some);
        if !all_media {
            return match paths {
                [one] => Self::check(one),
                _ => Self::Mixed,
            };
        }
        if paths.len() > ALBUM_LIMIT {
            return Self::TooMany { count: paths.len() };
        }
        let mut items = Vec::with_capacity(paths.len());
        for (path, kind) in paths.iter().zip(kinds.into_iter().flatten()) {
            match Self::check(path) {
                Self::Ready { path, name, size } => {
                    items.push(AlbumItem { path, name, size, kind })
                }
                other => return other,
            }
        }
        Self::Album { items }
    }

    /// The album's paths to send, when an album is ready.
    pub fn album_paths(&self) -> Option<Vec<String>> {
        match self {
            Self::Album { items } => Some(items.iter().map(|i| i.path.clone()).collect()),
            _ => None,
        }
    }

    /// The path to send, when it is ready.
    pub fn ready_path(&self) -> Option<&str> {
        match self {
            Self::Ready { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The staged file once sent.
    pub fn sent(&self, store: &Store) -> Option<Self> {
        let name = match self {
            Self::Ready { name, .. } => name,
            Self::Album { items } => items.first().map(|i| &i.name)?,
            _ => return None,
        };
        Some(Self::Sent {
            name: name.clone(),
            since: store.failures_total(),
            listed: outbound_named(store, name),
        })
    }

    /// Follows the store after Send: `Some(next)` when the chip changes (a
    /// failed `object.send` is shown; `None` removes the chip once the
    /// message is in the conversation).
    pub fn observe(&self, store: &Store) -> Option<Option<Self>> {
        let Self::Sent { name, since, listed } = self else { return None };
        if let Some(failure) =
            store.failures_since(*since).iter().rev().find(|f| f.method == methods::ATTACH_OBJECT)
        {
            let reason = i18n::backend_text(&failure.message);
            return Some(Some(Self::Failed { name: name.clone(), reason }));
        }
        (outbound_named(store, name) > *listed).then_some(None)
    }
}

fn outbound_named(store: &Store, name: &str) -> usize {
    store
        .objects()
        .filter(|o| o.direction == Direction::Outbound && o.name.as_deref() == Some(name))
        .count()
}

/// The chip above the composer row: name and size (or why not), and a
/// remove button that cancels it.
pub fn chip(
    staged: &Staged,
    on_remove: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let (muted, danger) = (theme.muted_foreground, theme.danger);
    if let Staged::Album { items } = staged {
        return album_chip(items, on_remove, cx);
    }
    let limit = i18n::size(Some(ramflux_desktop_sdk::ATTACHMENT_LIMIT));
    let album_limit = ALBUM_LIMIT.to_string();
    let mixed = tr("composer.attach.mixed").to_string();
    let too_many = tr_args("composer.attach.too_many", &[("limit", &album_limit)]).to_string();
    let (name, detail, error): (&str, SharedString, bool) = match staged {
        Staged::Album { .. } => ("", SharedString::default(), false),
        Staged::Mixed => (mixed.as_str(), SharedString::default(), true),
        Staged::TooMany { .. } => (too_many.as_str(), SharedString::default(), true),
        Staged::Ready { name, size, .. } => (name, i18n::size(Some(*size)).into(), false),
        Staged::TooLarge { name, size } => (
            name,
            tr_args(
                "composer.attach.too_large",
                &[("size", &i18n::size(Some(*size))), ("limit", &limit)],
            ),
            true,
        ),
        Staged::Unreadable { name, reason } => {
            (name, tr_args("composer.attach.unreadable", &[("reason", reason)]), true)
        }
        Staged::Sent { name, .. } => (name, tr("composer.attach.sending"), false),
        Staged::Failed { name, reason } => {
            (name, tr_args("composer.attach.failed", &[("reason", reason)]), true)
        }
    };
    let removable = !matches!(staged, Staged::Sent { .. });
    h_flex()
        .id("composer-attachment")
        .role(Role::Status)
        .aria_label(crate::i18n::labeled(name, &detail))
        .test_support()
        .gap(space(2.))
        .px(space(2.))
        .py(space(1.))
        .border_1()
        .border_color(if error { danger } else { theme.border })
        .rounded(theme.radius)
        .child(Icon::new(IconName::File).small().text_color(muted))
        .child(div().text_size(text_secondary()).min_w_0().truncate().child(name.to_owned()))
        .child(
            div()
                .id("composer-attachment-detail")
                .flex_1()
                .min_w_0()
                .text_size(text_caption())
                .text_color(if error { danger } else { muted })
                .child(detail)
                .test_support(),
        )
        .when(removable, |row| {
            row.child(
                Button::new("composer-attachment-remove")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label(tr("composer.attach.remove"))
                    .tooltip(tr("composer.attach.remove"))
                    .on_click(on_remove),
            )
        })
        .into_any_element()
}

/// The album above the composer row: a tile per picture or video (the
/// picture itself, a play mark for a video), the count, and a remove button.
fn album_chip(
    items: &[AlbumItem],
    on_remove: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let count = items.len().to_string();
    let label = tr_args("composer.attach.album", &[("count", &count)]);
    let tiles = items.iter().enumerate().map(|(index, item)| {
        let tile = div()
            .id(SharedString::from(format!("composer-album-item-{index}")))
            .aria_label(SharedString::from(item.name.clone()))
            .flex_none()
            .size(gpui_kit::px(40.))
            .rounded(gpui_kit::px(4.))
            .overflow_hidden()
            .bg(theme.muted)
            .flex()
            .items_center()
            .justify_center();
        match item.kind {
            MediaKind::Video => tile.child(Icon::new(IconName::Play).small().text_color(muted)),
            _ => tile.child(
                gpui_kit::img(std::path::PathBuf::from(&item.path))
                    .size_full()
                    .object_fit(gpui_kit::ObjectFit::Cover),
            ),
        }
    });
    h_flex()
        .id("composer-attachment")
        .role(Role::Status)
        .aria_label(label.clone())
        .test_support()
        .gap(space(2.))
        .px(space(2.))
        .py(space(1.))
        .border_1()
        .border_color(theme.border)
        .rounded(theme.radius)
        .child(h_flex().flex_1().min_w_0().flex_wrap().gap(space(1.)).children(tiles))
        .child(
            div()
                .id("composer-attachment-detail")
                .flex_none()
                .text_size(text_caption())
                .text_color(muted)
                .child(label)
                .test_support(),
        )
        .child(
            Button::new("composer-attachment-remove")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label(tr("composer.attach.album_remove"))
                .tooltip(tr("composer.attach.album_remove"))
                .on_click(on_remove),
        )
        .into_any_element()
}
