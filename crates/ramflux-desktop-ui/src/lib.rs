// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI Kit application layer and views for Ramflux Desktop.
//!
//! Data flows one way (rules R1 and R2):
//!
//! ```text
//! view --UiEvent (bubbling)--> workspace root --Intent--> StoreHandle
//!   --Effect--> source --EventEnvelope--> StoreHandle --Store::apply--> ChangeSet
//!   --StoreEvent--> views that own the changed area
//! ```
//!
//! - [`app`]: [`app::StoreHandle`], the only writer of the store and the
//!   only caller of the source; one session per account.
//! - [`bubble`]: [`bubble::EventSink`], the bubbling chain.
//! - [`root`]: [`root::IntentRoot`], where UI events become intents.
//! - [`confirm`]: the inline confirm strip.
//! - [`shell`], [`entry`], [`workspace`], [`settings`], [`palette`], [`dev`]:
//!   pages, overlays and panels.
//! - [`moments`]: inline moment renderers.
//! - [`file_dialog`]: native path prompts for every local path.
//! - [`launch`]: the local daemon launcher and launch settings.
//! - [`gate`]: controls for actions the backend cannot perform.
//! - [`list_state`]: loading and empty placeholders of lists.
//! - [`qr`]: QR codes of the user's own contact card.
//! - [`preferences`]: the per-device theme and language choices.
//! - [`notify`]: operating-system notifications with preview privacy.
//! - [`chrome`]: whether the window draws its own title bar.
//! - [`secret_field`]: secret inputs that never write to the clipboard.

#![forbid(unsafe_code)]
// Production code: no unwrap, expect, panic or `std::sync` locks (see the
// workspace `Cargo.toml`); tests may.
#![cfg_attr(
    not(test),
    deny(clippy::disallowed_types, clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]

pub mod actions;
pub mod app;
pub mod assets;
pub mod avatar;
pub mod bubble;
/// The card gallery and its conformance (test builds only).
#[cfg(feature = "card-gallery")]
pub mod card_gallery;
pub mod chrome;
pub mod confirm;
pub mod controls;
#[cfg(feature = "demo")]
pub mod dev;
pub mod emoji;
pub mod entry;
pub mod file_dialog;
pub mod gate;
pub mod i18n;
pub mod identity;
mod ids;
pub mod launch;
pub mod list_state;
pub mod message_shell;
pub mod modal;
pub mod moments;
pub mod notify;
pub mod page_header;
pub mod palette;
mod platform_repaint;
pub mod preferences;
pub mod qr;
pub mod root;
pub mod route;
pub mod secret_field;
pub mod settings;
pub mod shell;
pub mod status;
pub mod stickers;
pub mod style;
pub mod tone;
pub mod voice_playback;
pub mod workspace;

pub use assets::AppAssets;
pub use shell::Shell;
pub use workspace::Workspace;

/// The smallest window the application opens at, in pixels (width, height).
/// Below it the entry page's content (and the recovery phrase grid of four
/// 8.5rem cells) would no longer fit.
pub const MIN_WINDOW_SIZE: (f32, f32) = (640., 480.);

/// Initializes application-level state: the theme registry, fixed
/// appearance preferences (the default locale, the current theme mode;
/// nothing saved) and key bindings. The application then installs the
/// preferences saved on the device with [`preferences::install`].
///
/// Call after `gpui_kit::init` and before opening windows.
pub fn init(cx: &mut gpui_kit::App) {
    if let Err(error) = ramflux_desktop_navigation::theme::install(cx) {
        ramflux_desktop_sdk::local::app_log::warn(&format!("cannot install RF theme: {error}"));
    }
    preferences::install_fixed(cx);
    actions::bind_keys(cx);
}
