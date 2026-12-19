// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Desktop L1 onboarding contract: Desktop is a secondary device that links to
//! the primary mobile device by default and never exposes account creation or
//! recovery-phrase ceremonies on the entry page.

mod common;

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_ui::route::{EntryStep, Page};

#[gpui_kit::test]
fn desktop_entry_defaults_to_link_and_hides_creation_ceremony(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s13_born_v3");
    advance(cx, 2_000);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Account));

    // Even when the daemon reports born-v3 creation capability, Desktop L1
    // presents only Link This Device and hides Create / Restore paths.
    assert!(exists(cx, handle, "account-link-device"));
    assert!(!exists(cx, handle, "account-create-phrase"));
    assert!(!exists(cx, handle, "account-create"));
    assert!(!exists(cx, handle, "account-secret"));
    assert!(!exists(cx, handle, "entry-path-0"));
    assert!(!exists(cx, handle, "entry-path-1"));
    assert!(!exists(cx, handle, "entry-full-restore"));
}
