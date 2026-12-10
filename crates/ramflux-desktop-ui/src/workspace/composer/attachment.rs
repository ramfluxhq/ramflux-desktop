// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The files staged in the composer: chosen, checked, then sent.
//!
//! Files chosen in the native picker are checked at once against the most
//! the desktop sends ([`ramflux_desktop_sdk::ATTACHMENT_LIMIT`]). Pictures
//! and videos (up to 16) are staged together as one album, shown as a row
//! of tiles; any other file goes alone (a file and pictures are not mixed).
//! Each picture and video is assessed when it is picked
//! ([`ramflux_desktop_sdk::importer::assess`]): one that cannot be cleaned
//! of its location and other details carries a notice with "Send as file"
//! (its original, as its own message after the album) and "Remove"; it is
//! never sent while that is unresolved, and stays here after Send. An
//! animated picture over 15 MB is told it goes as its own, cleaned file
//! after the album. Nothing leaves silently.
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
use ramflux_desktop_sdk::importer::{Assessment, NotCleaned};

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
    /// How it goes on Send.
    pub route: Route,
}

/// How one picked picture or video goes on Send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Cleaned, in the album.
    Album,
    /// An animated picture over 15 MB: cleaned, as its own file after the
    /// album.
    CleanedFile,
    /// It cannot be cleaned; held here until the person chooses.
    Unresolved(NotCleaned),
    /// The person chose to send the original as its own file.
    Original,
}

/// A choice made on one item's notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemAction {
    /// Send the original as its own file.
    SendAsFile(usize),
    /// Take it out of the pick.
    Remove(usize),
}

/// What Send does with a staged album.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumSend {
    /// Cleaned pictures and videos, as one message with the caption.
    pub album: Vec<String>,
    /// Animated pictures over the cap, each its own cleaned file.
    pub cleaned_files: Vec<String>,
    /// Originals the person chose to send as files.
    pub originals: Vec<String>,
    /// What stays in the composer (unresolved items).
    pub kept: Vec<AlbumItem>,
}

impl AlbumSend {
    /// Whether Send sends anything of the album.
    pub fn sends(&self) -> bool {
        !(self.album.is_empty() && self.cleaned_files.is_empty() && self.originals.is_empty())
    }
}

fn route_of(assessment: Assessment) -> Route {
    match assessment {
        Assessment::Media(_) => Route::Album,
        Assessment::AnimatedAsFile => Route::CleanedFile,
        Assessment::NotCleaned(kind) => Route::Unresolved(kind),
        Assessment::File => Route::Unresolved(NotCleaned::Picture),
    }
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
                    let route = match ramflux_desktop_sdk::importer::assess(Path::new(&path)) {
                        Ok(assessment) => route_of(assessment),
                        Err(error) => return Self::Unreadable { name, reason: error.to_string() },
                    };
                    items.push(AlbumItem { path, name, size, kind, route });
                }
                other => return other,
            }
        }
        Self::Album { items }
    }

    /// What Send does with the staged album, when one is staged.
    pub fn album_send(&self) -> Option<AlbumSend> {
        let Self::Album { items } = self else { return None };
        let mut send = AlbumSend::default();
        for item in items {
            match item.route {
                Route::Album => send.album.push(item.path.clone()),
                Route::CleanedFile => send.cleaned_files.push(item.path.clone()),
                Route::Original => send.originals.push(item.path.clone()),
                Route::Unresolved(_) => send.kept.push(item.clone()),
            }
        }
        Some(send)
    }

    /// Applies a choice made on an item's notice; `None` when nothing is
    /// left staged.
    pub fn apply(self, action: ItemAction) -> Option<Self> {
        let Self::Album { mut items } = self else { return Some(self) };
        match action {
            ItemAction::SendAsFile(index) => {
                if let Some(item) = items.get_mut(index)
                    && matches!(item.route, Route::Unresolved(_))
                {
                    item.route = Route::Original;
                }
            }
            ItemAction::Remove(index) => {
                if index < items.len() {
                    items.remove(index);
                }
            }
        }
        (!items.is_empty()).then_some(Self::Album { items })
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
            Self::Album { items } => {
                items.iter().find(|i| !matches!(i.route, Route::Unresolved(_))).map(|i| &i.name)?
            }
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
    on_item: OnItem,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let (muted, danger) = (theme.muted_foreground, theme.danger);
    if let Staged::Album { items } = staged {
        return album_chip(items, on_remove, on_item, cx);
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

/// What a choice on an item's notice calls.
pub type OnItem = std::rc::Rc<dyn Fn(ItemAction, &mut gpui_kit::Window, &mut App)>;

/// The notice of one item that does not go in the album as it is: why, and
/// what the person can do (or what will happen).
fn item_notice(index: usize, item: &AlbumItem, on_item: &OnItem, cx: &App) -> Option<AnyElement> {
    let theme = cx.theme();
    let (text, icon, actions) = match item.route {
        Route::Album => return None,
        Route::Unresolved(kind) => (
            tr(match kind {
                NotCleaned::Picture => "composer.media.not_cleaned.picture",
                NotCleaned::Video => "composer.media.not_cleaned.video",
            }),
            IconName::TriangleAlert,
            true,
        ),
        Route::CleanedFile => (tr("composer.media.animated_as_file"), IconName::Info, false),
        Route::Original => (tr("composer.media.original_hint"), IconName::File, false),
    };
    let button = |id: &str, label: &str, action: ItemAction| {
        let on_item = on_item.clone();
        Button::new(SharedString::from(format!("composer-album-{id}-{index}")))
            .xsmall()
            .label(tr(label))
            .accessibility_label(i18n::labeled(&tr(label), &item.name))
            .on_click(move |_, window, cx| on_item(action, window, cx))
    };
    let mut buttons = h_flex().gap(space(1.)).flex_wrap();
    if actions {
        buttons = buttons.child(
            button("send-as-file", "composer.media.send_as_file", ItemAction::SendAsFile(index))
                .outline(),
        );
    }
    buttons = buttons
        .child(button("remove", "composer.media.remove_item", ItemAction::Remove(index)).ghost());
    Some(
        h_flex()
            .id(SharedString::from(format!("composer-album-notice-{index}")))
            .role(Role::Status)
            .aria_label(i18n::labeled(&item.name, &text))
            .test_support()
            .w_full()
            .items_start()
            .gap(space(2.))
            .child(
                div()
                    .flex_none()
                    .size(gpui_kit::px(28.))
                    .rounded(gpui_kit::px(4.))
                    .overflow_hidden()
                    .bg(theme.muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).small().text_color(if actions {
                        crate::tone::text(theme.warning, cx)
                    } else {
                        theme.muted_foreground
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(space(1.))
                    .child(
                        div()
                            .text_size(text_secondary())
                            .truncate()
                            .child(crate::i18n::bidi::strip_controls(&item.name).into_owned()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("composer-album-notice-text-{index}")))
                            .text_size(text_caption())
                            .line_height(gpui_kit::relative(1.3))
                            .text_color(theme.foreground)
                            .child(text)
                            .test_support(),
                    ),
            )
            .child(buttons)
            .into_any_element(),
    )
}

/// The album above the composer row: a tile per picture or video (the
/// picture itself, a play mark for a video), the count, a remove button,
/// and a notice under the tiles for each item that does not go in the album
/// as it is.
fn album_chip(
    items: &[AlbumItem],
    on_remove: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    on_item: OnItem,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let notices: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item_notice(index, item, &on_item, cx))
        .collect();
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
        // An item that does not go in the album as it is shows its kind
        // only (it may be too large or not decodable as a picture).
        let tile = tile.when(item.route != Route::Album, |tile| tile.opacity(0.6));
        match (item.kind, item.route) {
            (MediaKind::Video, _) => {
                tile.child(Icon::new(IconName::Play).small().text_color(muted))
            }
            (_, Route::Album) => tile.child(
                gpui_kit::img(std::path::PathBuf::from(&item.path))
                    .size_full()
                    .object_fit(gpui_kit::ObjectFit::Cover),
            ),
            _ => tile.child(Icon::new(IconName::File).small().text_color(muted)),
        }
    });
    let strip = h_flex()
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
        );
    if notices.is_empty() {
        return strip.into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(space(1.))
        .child(strip)
        .child(
            div()
                .id("composer-album-notices")
                .flex()
                .flex_col()
                .gap(space(2.))
                .px(space(2.))
                .py(space(2.))
                .border_1()
                .border_color(theme.border)
                .rounded(theme.radius)
                .children(notices),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-composer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn jpeg(path: &Path) {
        use image::ImageEncoder as _;
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 60)
            .write_image(&[90; 8 * 6 * 3], 8, 6, image::ExtendedColorType::Rgb8)
            .expect("encode");
        std::fs::write(path, bytes).expect("write");
    }

    #[test]
    fn an_item_that_cannot_be_cleaned_waits_for_the_person_and_never_rides_in_the_album() {
        let dir = folder("routes");
        let (a, b, webm) = (dir.join("a.jpg"), dir.join("b.jpg"), dir.join("clip.webm"));
        jpeg(&a);
        jpeg(&b);
        std::fs::write(&webm, [0x1A, 0x45, 0xDF, 0xA3, 0x9F]).expect("write");
        let huge = dir.join("huge.jpg");
        std::fs::write(&huge, [0xFF, 0xD8, 0xFF, 0xE0]).expect("write");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&huge)
            .and_then(|f| f.set_len(ramflux_desktop_sdk::importer::IMAGE_SOURCE_LIMIT + 1))
            .expect("length");
        let paths: Vec<String> =
            [&a, &webm, &huge, &b].iter().map(|p| p.display().to_string()).collect();
        let staged = Staged::check_all(&paths);
        let Staged::Album { items } = &staged else { panic!("{staged:?}") };
        let routes: Vec<Route> = items.iter().map(|i| i.route).collect();
        assert_eq!(
            routes,
            [
                Route::Album,
                Route::Unresolved(NotCleaned::Video),
                Route::Unresolved(NotCleaned::Picture),
                Route::Album
            ]
        );
        // Send now: the album goes without them; they stay with their notice.
        let send = staged.album_send().expect("album");
        assert_eq!(send.album, [paths[0].clone(), paths[3].clone()]);
        assert!(send.originals.is_empty() && send.cleaned_files.is_empty());
        assert_eq!(send.kept.len(), 2);
        // "Send as file" on the video: its original goes as its own file.
        let staged = staged.apply(ItemAction::SendAsFile(1)).expect("staged");
        let send = staged.album_send().expect("album");
        assert_eq!(send.originals, [paths[1].clone()]);
        assert!(!send.album.contains(&paths[1]));
        // "Remove" on the large picture takes it out of the pick.
        let staged = staged.apply(ItemAction::Remove(2)).expect("staged");
        let send = staged.album_send().expect("album");
        assert!(send.kept.is_empty() && send.sends());
        assert!(!send.album.contains(&paths[2]) && !send.originals.contains(&paths[2]));
        // "Send as file" never applies to an item that is cleaned.
        let staged = staged.apply(ItemAction::SendAsFile(0)).expect("staged");
        assert_eq!(staged.album_send().expect("album").album.first(), Some(&paths[0]));
        let one = Staged::check_all(&[paths[1].clone()]);
        assert_eq!(one.apply(ItemAction::Remove(0)), None, "nothing left staged");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
