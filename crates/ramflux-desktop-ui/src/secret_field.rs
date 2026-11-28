// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Secret inputs never write to the clipboard.
//!
//! The kit's input refuses Copy and Cut only while it is masked; its Show
//! toggle unmasks it, and from then on both work. A secret field (the
//! account code, a recovery phrase or word, a backup passphrase, a token) is
//! wrapped in [`no_copy`]: an ancestor that takes the input's Copy and Cut
//! actions in the capture phase and stops them there, before the input sees
//! them, whether they come from a shortcut or from the context menu. Paste
//! still works. The wrapper takes the full width, as the inputs it wraps do.

use gpui_kit::base::input::{Copy, Cut};
use gpui_kit::prelude::*;
use gpui_kit::{App, Div, IntoElement, Window, div};

/// `input` inside a container that drops Copy and Cut, masked or shown.
pub fn no_copy(input: impl IntoElement) -> Div {
    div()
        .w_full()
        .capture_action(|_: &Copy, _: &mut Window, cx: &mut App| cx.stop_propagation())
        .capture_action(|_: &Cut, _: &mut Window, cx: &mut App| cx.stop_propagation())
        .child(input)
}
