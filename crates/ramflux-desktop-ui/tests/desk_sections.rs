// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The workspace sections beside the conversation list: the group
//! directory with its member panel, the contact profile, and the strangers
//! area where replying never accepts.
mod common;
use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, TestAppContext};
use ramflux_desktop_core::{
    ContactRequest, DomainEvent, ParticipantId, RequestDirection, RequestState,
};
use ramflux_desktop_test::load_fixture;
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::workspace::WorkspaceRoute;

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

fn navigate(cx: &mut TestAppContext, handle: Handle, shell: &Entity<Shell>, route: WorkspaceRoute) {
    let workspace = workspace(cx, shell);
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.navigate(route, window, cx));
    });
}

#[gpui_kit::test]
fn a_contact_profile_shows_the_encryption_section_and_accepts_nothing(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1000);
    navigate(cx, handle, &shell, WorkspaceRoute::Contacts);
    assert!(exists(cx, handle, "contact-directory"));
    assert!(
        exists(cx, handle, "contacts-people"),
        "the people table is shown before a choice (design 07)"
    );
    let workspace = workspace(cx, &shell);
    let contact = cx
        .update(|cx| workspace.read(cx).contact_directory().read(cx).entry_ids(cx))
        .into_iter()
        .next();
    let Some(contact) = contact else { return };
    let profile = cx.update(|cx| workspace.read(cx).contact_profile().clone());
    cx.update(|cx| profile.update(cx, |p, cx| p.set_participant(Some(contact), cx)));
    cx.run_until_parked();
    assert!(exists(cx, handle, "contact-encryption"), "the Encryption section is shown");
    let before = effects(cx, &shell).len();
    assert!(
        !effects(cx, &shell).iter().any(|e| format!("{e:?}").contains("accept_change")),
        "opening a profile accepts nothing ({before} effects)"
    );
}

#[gpui_kit::test]
fn replying_to_a_stranger_is_unavailable_and_never_accepts(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    let mut scenario = load_fixture("s02_daily").expect("test: scenario");
    let request = ContactRequest {
        id: "req-stranger".into(),
        peer: ParticipantId::new("p-stranger"),
        direction: RequestDirection::Incoming,
        state: RequestState::Pending,
        note: Some("Hello from the review".into()),
        held_messages: 2,
        preview: None,
        expires_at: None,
    };
    scenario.timeline.push((10, DomainEvent::ContactRequestUpserted(request)));
    scenario.timeline.sort_by_key(|(at, _)| *at);
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&scenario, cx)));
    advance(cx, 1000);
    navigate(cx, handle, &shell, WorkspaceRoute::Strangers);
    assert!(exists(cx, handle, "strangers-area"));
    let workspace = workspace(cx, &shell);
    let area = cx.update(|cx| workspace.read(cx).strangers().clone());
    cx.update(|cx| area.update(cx, |a, cx| a.select(Some("req-stranger".into()), cx)));
    cx.run_until_parked();
    in_window(cx, handle, |w, _| {
        assert_eq!(
            w.find("stranger-reply").disabled(),
            Some(true),
            "reply without acceptance has no backend contract yet (typed unavailable)"
        );
        assert_eq!(w.find("stranger-report").disabled(), Some(true), "report is unavailable");
        assert_ne!(w.find("stranger-accept").disabled(), Some(true), "accept stays available");
    });
    let before = effects(cx, &shell).len();
    click(cx, handle, "stranger-reply");
    assert_eq!(effects(cx, &shell).len(), before, "a disabled reply sends nothing");
}

/// Design (`s12_mls_groups`) with its join requests open; `approve` also
/// opens the approval confirmation of the first request.
fn design_requests(cx: &mut TestAppContext) -> (Handle, Entity<Shell>) {
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    open_design_requests(cx, handle, &shell);
    (handle, shell)
}

/// The Groups route, Design as its row opens it, then its join requests.
fn open_design_requests(cx: &mut TestAppContext, handle: Handle, shell: &Entity<Shell>) {
    navigate(cx, handle, shell, WorkspaceRoute::Groups);
    advance(cx, 1_500);
    let workspace = workspace(cx, shell);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.show_mls_group(id, window, cx));
    });
    advance(cx, 600);
    click(cx, handle, "mls-header-info");
    advance(cx, 500);
    click(cx, handle, "mls-info-requests");
    advance(cx, 500);
    assert!(exists(cx, handle, "mls-request-approve-0"), "test: the requests are listed");
}

fn design_idle(cx: &mut TestAppContext, shell: &Entity<Shell>) -> bool {
    with_store(cx, shell, |s| {
        matches!(s.mls_admin_state("g-design"), ramflux_desktop_core::mls_group::AdminState::Idle)
    })
}

fn cancel_focused(cx: &mut TestAppContext, handle: Handle) -> Option<bool> {
    in_window(cx, handle, |w, _| w.find("mls-confirm-cancel").focused())
}

#[gpui_kit::test]
fn an_mls_confirmation_opens_on_cancel_and_the_opening_key_confirms_nothing(
    cx: &mut TestAppContext,
) {
    use gpui_kit::test::TestEventExt as _;
    let _locale = locale_guard();
    let (handle, shell) = design_requests(cx);
    click(cx, handle, "mls-request-approve-0");
    assert!(exists(cx, handle, "mls-confirm-ok"), "the approval asks first");
    assert_eq!(cancel_focused(cx, handle), Some(true), "the question opens on Cancel");

    // Escape cancels with no action.
    in_window(cx, handle, |w, cx| w.press("escape", cx));
    assert!(!exists(cx, handle, "mls-confirm-ok"), "Escape closes the question");
    assert!(design_idle(cx, &shell), "nothing was approved");

    // Return on the focused Cancel cancels with no action.
    click(cx, handle, "mls-request-approve-0");
    assert_eq!(cancel_focused(cx, handle), Some(true));
    in_window(cx, handle, |w, cx| w.press("enter", cx));
    assert!(!exists(cx, handle, "mls-confirm-ok"), "Return pressed Cancel");
    assert!(design_idle(cx, &shell), "nothing was approved");

    // The key that opened the question, still held (auto-repeat) after Tab
    // reached the confirm button, presses nothing.
    click(cx, handle, "mls-request-approve-0");
    in_window(cx, handle, |w, cx| w.press("tab", cx));
    assert_eq!(
        in_window(cx, handle, |w, _| w.find("mls-confirm-ok").focused()),
        Some(true),
        "Tab moves from Cancel to the confirm button"
    );
    in_window(cx, handle, |w, cx| {
        w.key_down("enter", true, cx);
        w.key_up("enter", cx);
    });
    assert!(exists(cx, handle, "mls-confirm-ok"), "a held key confirms nothing");
    assert!(design_idle(cx, &shell), "nothing was approved");

    // A fresh press of the focused confirm button confirms, once.
    in_window(cx, handle, |w, cx| w.press("enter", cx));
    assert!(!exists(cx, handle, "mls-confirm-ok"), "the question closed");
    advance(cx, 100);
    assert!(!design_idle(cx, &shell), "the approval runs");
}

#[gpui_kit::test]
fn mls_panels_and_confirmations_close_on_lock_account_removal_and_switch(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{
        Account, AccountId, AccountKind, LockState, Networking, SecureSessions,
    };
    let _locale = locale_guard();
    let (handle, shell) = design_requests(cx);
    let store = store_handle(cx, &shell);
    let inject = |cx: &mut TestAppContext, event: DomainEvent| {
        cx.update(|cx| {
            store.update(cx, |h, _| h.mock_mut().expect("test: a mock").inject(0, event));
        });
        advance(cx, 300);
    };
    let account = |lock_state| {
        DomainEvent::AccountUpdated(Account {
            id: AccountId::new("local"),
            label: "Local".to_owned(),
            kind: AccountKind::HumanInteractive,
            account_anchor: None,
            custodian_account_id: None,
            node_id: None,
            device_id: None,
            lock_state,
            self_participant_id: Some(ParticipantId::new("p-me")),
            secure_sessions: SecureSessions::Ready,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: Networking::Live,
        })
    };
    let reopen = |cx: &mut TestAppContext| {
        open_design_requests(cx, handle, &shell);
        click(cx, handle, "mls-request-approve-0");
        assert!(exists(cx, handle, "mls-confirm-ok"), "test: a question is open");
        assert!(exists(cx, handle, "mls-requests-body"), "test: the requests are open");
    };
    let closed = |cx: &mut TestAppContext, why: &str| {
        assert!(!exists(cx, handle, "mls-confirm-ok"), "{why}: the question closed");
        assert!(!exists(cx, handle, "mls-requests-body"), "{why}: the requests closed");
    };

    // Lock.
    click(cx, handle, "mls-request-approve-0");
    inject(cx, account(LockState::Locked));
    closed(cx, "lock");
    inject(cx, account(LockState::Unlocked));
    advance(cx, 1_500);

    // Account removal (another account's: the MLS state is cleared all the
    // same).
    reopen(cx);
    inject(cx, DomainEvent::AccountRemoved { account_id: AccountId::new("a-gone") });
    closed(cx, "account removal");

    // Account switch.
    reopen(cx);
    let scenario = load_fixture("s09_work_account").expect("test: a fixture");
    cx.update(|cx| {
        store.update(cx, |h, cx| {
            h.add_background_account(AccountId::new("a-work"), &scenario, cx);
        });
    });
    advance(cx, 300);
    cx.update(|cx| store.update(cx, |h, cx| h.set_active_account(&AccountId::new("a-work"), cx)));
    advance(cx, 600);
    closed(cx, "account switch");
}

#[gpui_kit::test]
fn show_on_the_unreadable_banner_loads_the_older_pages_then_scrolls_to_the_placeholder(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    advance(cx, 1_500);
    let workspace = workspace(cx, &shell);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.show_mls_group(id, window, cx));
    });
    // The first refresh brings the warnings in turn; three stay at the end.
    for _ in 0..50 {
        advance(cx, 1_000);
    }
    let show = ["mls-banner-show-0", "mls-banner-show-1"]
        .into_iter()
        .find(|id| exists(cx, handle, id))
        .expect("test: the unreadable banner has Show");
    let oldest = |cx: &mut TestAppContext| {
        with_store(cx, &shell, |s| {
            s.mls_timeline("g-design").and_then(|tl| tl.posted.keys().next().copied())
        })
    };
    assert!(oldest(cx).is_some_and(|o| o > 140), "test: the placeholder is older than the page");
    click(cx, handle, show);
    assert!(exists(cx, handle, "mls-banner-finding"), "Show reads in progress");
    for _ in 0..20 {
        advance(cx, 100);
    }
    assert!(oldest(cx).is_some_and(|o| o <= 140), "as many older pages as needed were loaded");
    assert!(!exists(cx, handle, "mls-banner-finding"), "Show is back");
    assert!(!exists(cx, handle, "mls-banner-unreadable-missing"), "the row was found");
    let conversation = cx.update(|cx| workspace.read(cx).conversation().clone());
    let highlighted = cx.update(|cx| conversation.read(cx).highlighted().cloned());
    assert_eq!(
        highlighted.as_ref().map(|m| m.as_str().to_owned()),
        Some("mls:g-design:undecryptable".to_owned()),
        "the placeholder row is highlighted"
    );
    assert!(
        in_window(cx, handle, |w, _| {
            w.try_find("moment-mls:g-design:undecryptable").is_some_and(|e| e.visible())
        }),
        "the placeholder row is in view"
    );
}

#[gpui_kit::test]
fn mls_inspector_uses_single_non_stacking_drawer_with_back_and_escape_navigation(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    advance(cx, 1_500);
    let workspace = workspace(cx, &shell);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.show_mls_group(id, window, cx));
    });
    advance(cx, 600);

    // Group header shows its avatar alongside title and member count.
    assert!(exists(cx, handle, "mls-header-avatar"), "MLS group header shows group avatar");

    // Opening Info docks into the single right-side inspector drawer (no modal card / no Back button at root).
    click(cx, handle, "mls-header-info");
    advance(cx, 500);
    assert!(exists(cx, handle, "mls-inspector-drawer"), "inspector drawer opens");
    assert!(exists(cx, handle, "mls-info"), "Info renders in the inspector drawer");
    assert!(exists(cx, handle, "mls-info-avatar"), "Group Info renders the group avatar");
    assert!(!exists(cx, handle, "mls-inspector-back"), "root inspector view has no Back button");

    // Navigating Info -> Members replaces the drawer view cleanly without stacking Info behind it.
    click(cx, handle, "mls-info-members");
    advance(cx, 300);
    assert!(exists(cx, handle, "mls-members"), "Members opens in the inspector drawer");
    assert!(!exists(cx, handle, "mls-info"), "Info is not stacked behind Members");
    assert!(exists(cx, handle, "mls-inspector-back"), "sub-view shows Back button");

    // Escape pops Members back to Info.
    in_window(cx, handle, |w, cx| w.press("escape", cx));
    assert!(!exists(cx, handle, "mls-members"), "Escape closes Members");
    assert!(exists(cx, handle, "mls-info"), "Escape returns to Info");
    assert!(!exists(cx, handle, "mls-inspector-back"), "Back button hides at root");

    // Navigating Info -> Settings and clicking Back returns cleanly to Info.
    click(cx, handle, "mls-info-settings");
    advance(cx, 300);
    assert!(exists(cx, handle, "mls-settings"), "Settings opens in the inspector drawer");
    assert!(!exists(cx, handle, "mls-info"), "Info is not stacked behind Settings");
    click(cx, handle, "mls-inspector-back");
    assert!(!exists(cx, handle, "mls-settings"), "Back closes Settings");
    assert!(exists(cx, handle, "mls-info"), "Back returns to Info");

    // Navigating Info -> Requests -> Confirm keeps Confirm above the drawer; Escape closes
    // Confirm first, then pops Requests -> Info, then closes the drawer.
    click(cx, handle, "mls-info-requests");
    advance(cx, 500);
    assert!(exists(cx, handle, "mls-requests"), "Requests opens in the inspector drawer");
    assert!(!exists(cx, handle, "mls-info"), "Info is not stacked behind Requests");
    click(cx, handle, "mls-request-approve-0");
    assert!(exists(cx, handle, "mls-confirm-ok"), "centered confirmation modal opens above drawer");
    assert!(exists(cx, handle, "mls-requests"), "Requests stays docked beneath Confirm");

    in_window(cx, handle, |w, cx| w.press("escape", cx));
    assert!(!exists(cx, handle, "mls-confirm-ok"), "first Escape closes Confirm only");
    assert!(exists(cx, handle, "mls-requests"), "Requests remains open after Confirm closes");

    in_window(cx, handle, |w, cx| w.press("escape", cx));
    assert!(!exists(cx, handle, "mls-requests"), "second Escape pops Requests");
    assert!(exists(cx, handle, "mls-info"), "second Escape returns to Info");

    in_window(cx, handle, |w, cx| w.press("escape", cx));
    assert!(!exists(cx, handle, "mls-info"), "third Escape closes Info");
    assert!(!exists(cx, handle, "mls-inspector-drawer"), "inspector drawer closes cleanly");
}

#[gpui_kit::test]
fn mls_group_avatar_displays_busy_and_error_states_in_group_info(cx: &mut TestAppContext) {
    use ramflux_desktop_core::mls_group::{AvatarResult, MlsAvatar};
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    advance(cx, 1_500);
    let workspace = workspace(cx, &shell);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.show_mls_group(id, window, cx));
    });
    advance(cx, 600);

    let store = store_handle(cx, &shell);
    let inject = |cx: &mut TestAppContext, event: DomainEvent| {
        cx.update(|cx| {
            store.update(cx, |h, _| h.mock_mut().expect("test: a mock").inject(0, event));
        });
        advance(cx, 200);
    };

    click(cx, handle, "mls-header-info");
    advance(cx, 500);

    // Mark the group as having an avatar so Remove photo is available.
    inject(
        cx,
        DomainEvent::MlsAvatarOutcome {
            group_id: "g-design".to_owned(),
            result: AvatarResult::Set {
                log_seq: Some(10),
                avatar: Some(MlsAvatar { avatar_id: "av-1".to_owned(), updated_at: None }),
            },
        },
    );

    assert!(exists(cx, handle, "mls-info-avatar"), "Group Info renders the avatar");
    assert!(exists(cx, handle, "mls-info-avatar-clear"), "admin sees Remove photo");
    assert!(!exists(cx, handle, "mls-info-avatar-busy"), "initially idle");
    assert!(!exists(cx, handle, "mls-info-avatar-error"), "initially no error");

    // Clicking Remove photo sets busy state immediately until an outcome arrives.
    click(cx, handle, "mls-info-avatar-clear");
    assert!(exists(cx, handle, "mls-info-avatar-busy"), "spinner status appears while updating");

    // A failure clears busy and shows a visible error alert instead of failing silently.
    inject(
        cx,
        DomainEvent::MlsAvatarOutcome {
            group_id: "g-design".to_owned(),
            result: AvatarResult::Failed { code: "not_admin".to_owned() },
        },
    );
    assert!(!exists(cx, handle, "mls-info-avatar-busy"), "busy clears on failure");
    assert!(exists(cx, handle, "mls-info-avatar-error"), "error alert surfaces avatar failure");

    // Retrying clears the prior error and completes cleanly on Cleared.
    click(cx, handle, "mls-info-avatar-clear");
    assert!(exists(cx, handle, "mls-info-avatar-busy"), "busy reappears on retry");
    assert!(!exists(cx, handle, "mls-info-avatar-error"), "prior error clears on retry");
    inject(
        cx,
        DomainEvent::MlsAvatarOutcome {
            group_id: "g-design".to_owned(),
            result: AvatarResult::Cleared { log_seq: Some(11) },
        },
    );
    assert!(!exists(cx, handle, "mls-info-avatar-busy"), "busy clears on success");
    assert!(!exists(cx, handle, "mls-info-avatar-error"), "no error after success");
    assert!(!exists(cx, handle, "mls-info-avatar-clear"), "Remove photo hides once cleared");
}

#[gpui_kit::test]
fn mls_group_info_sections_settings_cancel_and_profile_dock_work_for_mls_groups(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    advance(cx, 1_500);
    let workspace = workspace(cx, &shell);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| {
            w.show_mls_group(id, window, cx);
            w.open_tool(ramflux_desktop_ui::workspace::DockTool::Contacts, window, cx);
        });
    });
    advance(cx, 600);

    // ProfileDock renders the MLS group summary (avatar, name, member count, inspector buttons).
    assert!(exists(cx, handle, "dock-profile-mls-group"), "ProfileDock shows MLS group summary");
    assert!(exists(cx, handle, "dock-profile-mls-avatar"), "ProfileDock renders group avatar");
    assert!(exists(cx, handle, "dock-profile-mls-name"), "ProfileDock renders group name");
    assert!(exists(cx, handle, "dock-profile-mls-members"), "ProfileDock renders member count");
    assert!(exists(cx, handle, "profile-technical"), "ProfileDock keeps Technical details");

    // Clicking Group info from ProfileDock opens the structured Group Info inspector.
    click(cx, handle, "dock-profile-mls-open-info");
    advance(cx, 500);
    assert!(exists(cx, handle, "mls-info-hero"), "Group Info renders hero card");
    assert!(exists(cx, handle, "mls-info-section-details"), "Group Info renders Details section");
    assert!(
        exists(cx, handle, "mls-info-section-admin"),
        "Group Info renders Moderation & admin section for admins"
    );
    assert!(
        exists(cx, handle, "mls-info-section-danger"),
        "Group Info renders Danger zone section"
    );

    // Settings exposes a Cancel button that steps cleanly back to Group Info.
    click(cx, handle, "mls-info-settings");
    advance(cx, 300);
    assert!(exists(cx, handle, "mls-settings-cancel"), "Group Settings shows Cancel button");
    click(cx, handle, "mls-settings-cancel");
    assert!(!exists(cx, handle, "mls-settings"), "Cancel closes Group Settings");
    assert!(exists(cx, handle, "mls-info"), "Cancel returns to Group Info");
}
