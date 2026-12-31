// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! UI integration tests of the interactions the design alignment added: the
//! identity popover (switch, window commands), the Unread chip, the people
//! table and its keyboard cursor, the dock tabs and section tools, the
//! Appearance mode control, the Agents section, and the status banner's source
//! alarm.

mod common;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{AccountId, DomainEvent, SourceStatus};
use ramflux_desktop_test::load_fixture;
use ramflux_desktop_ui::preferences::{self, ThemeChoice};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::workspace::{DockTool, WorkspaceRoute};

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

fn navigate(
    cx: &mut TestAppContext,
    handle: Handle,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::Shell>,
    route: WorkspaceRoute,
) {
    let workspace = workspace(cx, shell);
    in_window(cx, handle, |window, cx| {
        workspace.update(cx, |w, cx| w.navigate(route, window, cx));
    });
}

#[gpui_kit::test]
fn the_identity_popover_switches_accounts_and_the_palette_has_a_visible_entry(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 2_000);
    click(cx, handle, "nav-account");
    assert!(exists(cx, handle, "identity-menu"), "the avatar opens the identity popover");
    for id in ["identity-palette", "identity-theme", "identity-settings"] {
        assert!(!exists(cx, handle, id), "{id}: the popover is identity only (board B01)");
    }
    // One lock concept (D-6, lead decision 10.12): the only manual lock is
    // "Lock now" in Settings › App lock; the popover offers no session lock.
    assert!(!exists(cx, handle, "identity-lock"), "no lock in the identity popover");
    // Accounts are named by their display name, never by their id.
    let spoken = in_window(cx, handle, |window, _| {
        ["identity-a-personal", "identity-a-work"]
            .map(|id| window.find(id).label().map(str::to_owned).unwrap_or_default())
    });
    for label in spoken {
        assert!(!label.is_empty() && !label.contains("a-personal") && !label.contains("a-work"));
    }
    click(cx, handle, "identity-switch-a-work");
    let store = store_handle(cx, &shell);
    assert_eq!(
        cx.update(|cx| store.read(cx).active_account().cloned()),
        Some(AccountId::new("a-work")),
        "Switch shows the other account"
    );
    click(cx, handle, "open-palette");
    assert!(cx.update(|cx| shell.read(cx).is_palette_open()), "the palette opens by pointer");
}

#[gpui_kit::test]
fn conversation_list_header_omits_unread_filter_pills_while_preserving_unread_badges(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    for locale in ["en", "zh-CN"] {
        ramflux_desktop_ui::i18n::set_locale(locale);
        let stack = cx.update(|cx| shell.read(cx).workspace().read(cx).conversation_list().clone());
        in_window(cx, handle, |window, cx| {
            stack.update(cx, |s, cx| s.reload(cx));
            window.refresh();
            window.render_frame(cx);
        });
        assert!(
            !exists(cx, handle, "stack-filters")
                && !exists(cx, handle, "stack-filter-all")
                && !exists(cx, handle, "stack-filter-unread"),
            "Unread filter tag bar must be absent in locale {locale}"
        );
        assert!(exists(cx, handle, "stack-c-team"), "read conversation stays listed in {locale}");
        assert!(exists(cx, handle, "stack-c-lena"), "unread conversation stays listed in {locale}");
        assert!(
            exists(cx, handle, "nav-messages-badge"),
            "Messages navigation rail unread total remains intact in {locale}"
        );
    }
    ramflux_desktop_ui::i18n::set_locale("en");
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    navigate(cx, handle, &shell, WorkspaceRoute::Messages);
    assert!(exists(cx, handle, "stack-c-team"));
}

#[gpui_kit::test]
fn the_people_table_opens_a_profile_by_pointer_and_by_keyboard(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1_000);
    navigate(cx, handle, &shell, WorkspaceRoute::Contacts);
    assert!(exists(cx, handle, "contacts-people"), "the people table before a choice");
    click(cx, handle, "contacts-view-p-lena");
    assert!(exists(cx, handle, "contact-encryption"), "View profile opens the profile");
    click(cx, handle, "contacts-people-entry");
    assert!(exists(cx, handle, "contacts-people"), "People returns to the table");
    // The search field's cursor moves over the table; Enter opens the row.
    click(cx, handle, "contacts-search-input");
    in_window(cx, handle, |window, cx| {
        window.press("down", cx);
        window.press("enter", cx);
    });
    assert!(exists(cx, handle, "contact-encryption"), "Enter opens the row under the cursor");
}

#[gpui_kit::test]
fn the_dock_panel_switches_tools_by_its_tabs_and_closes(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    show_context(cx, handle, &shell, "c-lena");
    click(cx, handle, "rail-objects");
    let open = |cx: &mut TestAppContext| {
        let w = workspace(cx, &shell);
        cx.update(|cx| w.read(cx).open_tool_kind())
    };
    assert_eq!(open(cx), Some(DockTool::Objects));
    assert!(exists(cx, handle, "dock-panel-objects"));
    assert!(exists(cx, handle, "dock-rail"), "the header keeps its tools (board H01)");
    click(cx, handle, "dock-tab-contacts");
    assert_eq!(open(cx), Some(DockTool::Contacts), "a tab switches the tool");
    click(cx, handle, "dock-close-contacts");
    assert_eq!(open(cx), None, "Close closes the dock");
    // Boards 03/06/07: a section page has no tools; they belong to a
    // conversation (ruling b).
    navigate(cx, handle, &shell, WorkspaceRoute::Contacts);
    assert!(!exists(cx, handle, "dock-rail"), "no tool row on a section page");
}

#[gpui_kit::test]
fn the_appearance_mode_control_sets_light_dark_and_follow_system(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1_000);
    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Appearance, cx))
    });
    cx.run_until_parked();
    click(cx, handle, "appearance-mode-dark");
    assert!(cx.update(|cx| cx.theme().is_dark()), "Dark paints the dark set");
    click(cx, handle, "appearance-mode-light");
    assert!(!cx.update(|cx| cx.theme().is_dark()), "Light paints the light set");
    click(cx, handle, "appearance-mode-system");
    assert_eq!(cx.update(|cx| preferences::theme_choice(cx)), ThemeChoice::System);
    assert!(!exists(cx, handle, "appearance-dark-toggle"), "one appearance control, not two");
    cx.update(preferences::install_fixed);
}

#[gpui_kit::test]
fn the_navigation_rail_omits_the_removed_tasks_entry(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, _shell) = open(cx, "s02_daily");
    advance(cx, 1_000);
    assert!(!exists(cx, handle, "nav-tasks"), "standalone Tasks rail entry was removed");
    assert!(!exists(cx, handle, "tasks-area"), "standalone Tasks section was removed");
}

#[gpui_kit::test]
fn rail_and_conversation_selection_states_track_the_active_destination(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);

    let toggled = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, handle, move |w, _| w.find(id).checked())
    };
    assert_eq!(toggled(cx, "nav-messages"), Some(true), "Messages starts active");
    assert_eq!(toggled(cx, "nav-groups"), Some(false));
    assert_eq!(toggled(cx, "nav-agents"), Some(false));
    assert_eq!(toggled(cx, "nav-contacts"), Some(false));
    assert_eq!(toggled(cx, "nav-settings"), Some(false));

    click(cx, handle, "stack-c-lena");
    let current = |cx: &mut TestAppContext| {
        let w = workspace(cx, &shell);
        cx.update(|cx| w.read(cx).current_context().cloned())
    };
    assert_eq!(current(cx), Some(ramflux_desktop_core::ContextId::new("c-lena")));
    click(cx, handle, "stack-c-team");
    assert_eq!(current(cx), Some(ramflux_desktop_core::ContextId::new("c-team")));

    click(cx, handle, "nav-groups");
    assert_eq!(toggled(cx, "nav-groups"), Some(true), "Groups rail item becomes active");
    assert_eq!(toggled(cx, "nav-messages"), Some(false));

    click(cx, handle, "nav-settings");
    assert_eq!(toggled(cx, "nav-settings"), Some(true), "Settings rail item becomes active");
    assert_eq!(toggled(cx, "nav-groups"), Some(false));
    click(cx, handle, "settings-section-appearance");
    assert_eq!(
        toggled(cx, "settings-section-appearance"),
        Some(true),
        "Appearance settings item becomes active"
    );
}

#[gpui_kit::test]
fn rail_shows_live_unread_badges_for_direct_messages_and_mls_groups(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    // s02_daily has unread direct messages (Lena); nav-messages carries its badge.
    assert!(
        exists(cx, handle, "nav-messages-badge"),
        "direct message unread badge appears on Messages rail item"
    );
    assert!(
        !exists(cx, handle, "nav-groups-badge"),
        "Groups rail item hides its badge when no MLS groups have unread traffic"
    );
    let mut scenario = load_fixture("s02_daily").expect("test: scenario");
    let group = ramflux_desktop_core::mls_group::MlsGroupSummary {
        group_id: "g-titanium".to_owned(),
        name: "Design".to_owned(),
        description: String::new(),
        tier: 100,
        members: 4,
        leaves: 4,
        agents: 0,
        approval: false,
        my_role: ramflux_desktop_core::mls_group::MlsRole::Member,
        host_node: "n-1".to_owned(),
        push: ramflux_desktop_core::mls_group::PushSetting::All,
        catch_up: None,
        privacy_delay: ramflux_desktop_core::mls_group::PrivacyDelay::None,
        quota_post: None,
        quota_commit: None,
        last_log_seq: 1,
        warnings: Vec::new(),
        last_activity_at: None,
        unread: 3,
        unread_mentions: 0,
        read_log_seq: 0,
        last_post: None,
        dissolved: false,
        dissolved_at_log_seq: None,
        owner: None,
        closer_unverified: false,
        avatar: None,
        pending_requests: None,
        head_commit_log_seq: None,
        roster_ready: true,
        readiness: None,
        pinned: false,
        pin_order: None,
        archived: false,
        hidden: false,
    };
    scenario.timeline.push((
        3_100,
        DomainEvent::MlsGroupsListed { rows: vec![group], cursor: None, first_page: true },
    ));
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&scenario, cx)));
    advance(cx, 3_200);
    assert!(
        exists(cx, handle, "nav-groups-badge"),
        "MLS group unread badge appears on Groups rail item when unread > 0"
    );
    let badge_label = in_window(cx, handle, |w, _| {
        w.find("nav-groups-badge").label().map(str::to_owned).unwrap_or_default()
    });
    assert!(badge_label.contains('3'), "Groups badge announces unread count: {badge_label}");
    click(cx, handle, "nav-groups");
    assert!(exists(cx, handle, "mls-group-mls:g-titanium"), "MLS group row renders");
}

#[gpui_kit::test]
fn the_agents_section_opens_the_private_conversation_with_its_profile(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    click(cx, handle, "nav-agents");
    assert_eq!(
        {
            let w = workspace(cx, &shell);
            cx.update(|cx| w.read(cx).route())
        },
        WorkspaceRoute::Agents
    );
    assert!(exists(cx, handle, "agent-roster"));
    click(cx, handle, "agent-p-orbit");
    assert_eq!(
        {
            let w = workspace(cx, &shell);
            cx.update(|cx| w.read(cx).current_context().cloned())
        },
        Some(ramflux_desktop_core::ContextId::new("c-orbit"))
    );
    // One profile entry: the rail's Profile, no second button in the header.
    assert!(!exists(cx, handle, "conversation-agent-profile"));
    // Agent DM uses the clean message composer directly (no task-vs-message split)
    // and hides Voice/Video Call buttons.
    assert!(!exists(cx, handle, "composer-receiver"));
    assert!(!exists(cx, handle, "composer-mode"));
    assert!(!exists(cx, handle, "conversation-call"));
    assert!(!exists(cx, handle, "conversation-video-call"));
}

#[gpui_kit::test]
fn the_banner_raises_the_source_alarm_only_while_the_daemon_is_not_connected(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    assert!(!exists(cx, handle, "status-source-value"), "connected: no alarm");
    let mut scenario = load_fixture("s02_daily").expect("test: scenario");
    scenario.timeline.push((3_100, DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)));
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&scenario, cx)));
    advance(cx, 3_200);
    assert!(exists(cx, handle, "status-source-value"), "disconnected: the banner says so");
}
