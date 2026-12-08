// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Secret inputs never write to the clipboard.
//!
//! The kit's input refuses Copy and Cut only while it is masked; its Show
//! toggle unmasks it, and from then on both work. A secret field (the
//! account code, a recovery phrase or word, a backup passphrase, a token) is
//! wrapped in [`no_copy`]: an ancestor that takes the input's Copy and Cut
//! actions in the capture phase and stops them there, before the input sees
//! them, whether they come from a shortcut or from the context menu. Paste
//! still works. The wrapper takes the full width, as the inputs it wraps do.
//!
//! The field's context menu says the same, masked or shown, as a secure
//! text field does: Cut and Copy are listed disabled, Paste and Select All
//! enabled. The menu is the kit's own (the input's custom menu builder), so
//! the kit stays as it is.

use gpui_kit::base::input::{Copy, Cut, Paste, SelectAll};
use gpui_kit::component::input::Input;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::prelude::*;
use gpui_kit::{App, Div, Window, div};

use crate::i18n::tr;

/// `input` inside a container that drops Copy and Cut, masked or shown,
/// with a context menu that shows them disabled.
pub fn no_copy(input: Input) -> Div {
    div()
        .w_full()
        .capture_action(|_: &Copy, _: &mut Window, cx: &mut App| cx.stop_propagation())
        .capture_action(|_: &Cut, _: &mut Window, cx: &mut App| cx.stop_propagation())
        .child(input.context_menu(|menu, _, _| secret_menu(menu)))
}

/// The context menu of a secret field: Cut and Copy disabled, then Paste
/// and Select All.
fn secret_menu(menu: NativeMenu) -> NativeMenu {
    menu.menu_with_disabled(tr("secret_field.cut"), true, Box::new(Cut))
        .menu_with_disabled(tr("secret_field.copy"), true, Box::new(Copy))
        .menu(tr("secret_field.paste"), Box::new(Paste))
        .separator()
        .menu(tr("secret_field.select_all"), Box::new(SelectAll))
}
