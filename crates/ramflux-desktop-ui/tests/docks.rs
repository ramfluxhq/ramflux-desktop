// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! UI integration tests, one per dock, plus summoned versus pinned docks.
//! Each asserts the intents and effects its actions produce.

mod common;

use common::*;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{MouseButton, TestAppContext};
use ramflux_desktop_core::{ContextId, GrantId, GrantState, MomentId, methods};
use ramflux_desktop_ui::workspace::DockTool;

/// Clicks the menu item labeled `label` (popup menus are labeled rows).
fn click_label(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    label: &str,
) {
    let label = label.to_owned();
    in_window(cx, handle, move |window, cx| {
        let at = window.find_by_label(&label).bounds().center();
        gpui_kit::test::TestEventExt::pointer_down(window, at, MouseButton::Left, cx);
        gpui_kit::test::TestEventExt::pointer_up(window, at, MouseButton::Left, cx);
    });
}

#[gpui_kit::test]
fn objects_dock_lists_transfers_and_pulls(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    click(cx, handle, "rail-objects");
    assert!(exists(cx, handle, "dock-content-objects"));
    let workspace = workspace(cx, &shell);
    let ids = cx.update(|cx| {
        let dock = workspace.read(cx).objects_dock().clone();
        dock.read(cx).object_ids(cx)
    });
    assert_eq!(ids, ["o-floorplan", "o-moodboard", "o-specs"]);
    click(cx, handle, "objects-pull-o-specs");
    let body = last_body(cx, &shell, methods::OBJECT_PULL);
    assert_eq!(body["object_id"], "o-specs");
}

#[gpui_kit::test]
fn contacts_dock_answers_requests(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s04_safety");
    advance(cx, 1_000);
    click(cx, handle, "nav-contacts");
    assert!(exists(cx, handle, "dock-contacts"));
    in_window(cx, handle, |window, cx| {
        window.within("contacts-request-m-noor").click("accept", cx)
    });
    assert_eq!(last_body(cx, &shell, methods::CONTACT_ACCEPT)["moment_id"], "m-noor");
}

#[gpui_kit::test]
fn members_dock_kicks_through_the_confirm_strip(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s05_group_governance");
    advance(cx, 500);
    click(cx, handle, "rail-members");
    assert!(exists(cx, handle, "dock-content-members"));

    in_window(cx, handle, |window, cx| window.within("member-add-p-mira").click("add", cx));
    let body = last_body(cx, &shell, methods::GROUP_ADD_MEMBER);
    assert_eq!(body["participant_id"], "p-mira", "adding a contact is low risk: no confirmation");
    advance(cx, 1_200);

    in_window(cx, handle, |window, cx| window.within("member-p-tomas").click("member-actions", cx));
    click_label(cx, handle, &ramflux_desktop_ui::i18n::tr("dock.members.kick"));
    assert!(strip_open(cx, &shell), "kicking needs the confirmation");
    assert!(!effects(cx, &shell).contains(&methods::GROUP_KICK.to_owned()));
    tap_confirm(cx, handle);
    let body = last_body(cx, &shell, methods::GROUP_KICK);
    assert_eq!(body["participant_id"], "p-tomas");
    assert_eq!(body["context_id"], "c-garden");
    assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    advance(cx, 300);
    let members = with_store(cx, &shell, |s| {
        s.context(&ContextId::new("c-garden")).map(|c| c.participants.len())
    });
    assert_eq!(members, Some(3));
    assert!(
        exists_in(cx, handle, "moment-m-removed", "governance-record"),
        "the governance moment"
    );

    let store = store_handle(cx, &shell);
    let path = cx.update(|cx| {
        store.read(cx).inspector().root_intents().find_map(|entry| match entry {
            ramflux_desktop_ui::app::InspectorEntry::UiEvent {
                path,
                kind: "GovernanceRequested",
                ..
            } => Some(path.clone()),
            _ => None,
        })
    });
    assert_eq!(path.as_deref(), Some("Workspace > Context(c-garden) > Panel(dock.members)"));
}

#[gpui_kit::test]
fn approvals_dock_revokes_with_confirmation_and_lists_the_audit(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s03_intervention");
    advance(cx, 1_000);
    click(cx, handle, "rail-approvals");
    assert!(exists(cx, handle, "dock-content-approvals"));

    in_window(cx, handle, |window, cx| {
        window.within("approvals-grant-g-calendar").click("revoke", cx)
    });
    assert!(strip_open(cx, &shell), "revoking needs the confirmation");
    tap_confirm(cx, handle);
    let body = last_body(cx, &shell, methods::GRANT_REVOKE);
    assert_eq!(body["grant_id"], "g-calendar");
    assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    advance(cx, 200);
    let state = with_store(cx, &shell, |s| s.grant(&GrantId::new("g-calendar")).map(|g| g.state));
    assert_eq!(state, Some(GrantState::Revoked));

    in_window(cx, handle, |window, cx| {
        window.within("approvals-standing-sa-calendar").click("revoke", cx)
    });
    tap_confirm(cx, handle);
    assert_eq!(last_body(cx, &shell, methods::STANDING_REVOKE)["approval_id"], "sa-calendar");
    // Let the source answer the revocation before reading the audit.
    advance(cx, 200);

    in_window(cx, handle, |window, cx| {
        window.within("approvals-pending-g-rotate").click("approve", cx)
    });
    assert!(
        strip_open(cx, &shell),
        "a high-risk pending grant decided from the dock still needs the confirmation"
    );
    let audit = with_store(cx, &shell, |s| s.audit().len());
    assert!(audit >= 3, "the audit lists the confirmed revocations");
}

#[gpui_kit::test]
fn evidence_dock_is_read_only(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s03_intervention");
    advance(cx, 1_000);
    // Evidence has no rail entry (in a direct chat its content is the Profile
    // panel's "Technical details"); a group chat reaches it by its shortcut.
    assert!(!exists(cx, handle, "rail-evidence"));
    in_window(cx, handle, |window, cx| window.press("secondary-alt-5", cx));
    assert!(exists(cx, handle, "dock-content-evidence"));
    let workspace = workspace(cx, &shell);
    let open = cx.update(|cx| workspace.read(cx).open_tool_kind());
    assert_eq!(open, Some(DockTool::Evidence));
    assert!(effects(cx, &shell).is_empty(), "showing evidence sends nothing");
    let franking = with_store(cx, &shell, |s| {
        s.moment(&MomentId::new("m-ask")).map(|m| format!("{:?}", m.kind).contains("frank:"))
    });
    assert_eq!(franking, Some(true));
}

#[gpui_kit::test]
fn summoned_docks_close_on_context_change_and_pinned_docks_stay(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    let workspace = workspace(cx, &shell);
    let open_tool = |cx: &mut TestAppContext| cx.update(|cx| workspace.read(cx).open_tool_kind());
    click(cx, handle, "rail-objects");
    assert_eq!(open_tool(cx), Some(DockTool::Objects));
    show_context(cx, handle, &shell, "c-lena");
    assert_eq!(open_tool(cx), None, "a summoned tool closes when the context changes");

    click(cx, handle, "rail-objects");
    click(cx, handle, "dock-pin-objects");
    let pinned = cx.update(|cx| workspace.read(cx).pinned_tool());
    assert_eq!(pinned, Some(DockTool::Objects));
    show_context(cx, handle, &shell, "c-orbit");
    assert_eq!(open_tool(cx), Some(DockTool::Objects), "a pinned tool stays open");
    assert!(effects(cx, &shell).is_empty(), "dock layout is view-local");
}

#[gpui_kit::test]
fn the_whole_dock_layout_persists_and_restores_under_its_schema(cx: &mut TestAppContext) {
    use ramflux_desktop_ui::shell::ShellOptions;
    use ramflux_desktop_ui::workspace::{LAYOUT_SCHEMA, PrefsStore};

    let dir = std::env::temp_dir().join(format!("ramflux-dock-layout-{}", std::process::id()));
    let path = dir.join("dock-layout.json");
    let _ = std::fs::remove_dir_all(&dir);
    let options = ShellOptions {
        prefs: PrefsStore::at(path.clone()),
        ..ShellOptions::for_scenario("s02_daily", true)
    };
    let (handle, shell) = open_with(cx, options.clone());
    advance(cx, 3_000);
    click(cx, handle, "rail-approvals");
    click(cx, handle, "dock-pin-approvals");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("layout file")).expect("json");
    assert_eq!(saved["schema"], LAYOUT_SCHEMA);
    assert_eq!(saved["pinned"], "Approvals");
    assert_eq!(saved["layout"]["version"], LAYOUT_SCHEMA);
    let before = {
        let workspace = workspace(cx, &shell);
        cx.update(|cx| workspace.read(cx).dock_layout(cx))
    };

    // Only the dumped tree says 333 px; the separate width field says 420.
    // Seeing 333 after relaunch proves the tree itself was loaded.
    let mut edited = saved.clone();
    edited["layout"]["right_dock"]["size"] = serde_json::json!(333.0);
    edited["width"] = serde_json::json!(420.0);
    std::fs::write(&path, edited.to_string()).expect("edit layout");

    let (_, again) = open_with(cx, options);
    advance(cx, 100);
    let workspace = workspace(cx, &again);
    let (open, after) =
        cx.update(|cx| (workspace.read(cx).open_tool_kind(), workspace.read(cx).dock_layout(cx)));
    assert_eq!(open, Some(DockTool::Approvals), "the pinned tool reopens");
    let size = |state: &gpui_kit::component::dock::DockAreaState| {
        state.right_dock.as_ref().map(|d| f32::from(d.size()))
    };
    assert_eq!(size(&after), Some(333.0), "the persisted tree is loaded, not rebuilt");
    let panels = |state: &gpui_kit::component::dock::DockAreaState| {
        state.right_dock.as_ref().map(|d| d.panel().clone())
    };
    assert_eq!(panels(&after), panels(&before), "tabs and the active tab restore");
    assert_eq!(after.center.children, before.center.children, "the center tree restores");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn a_call_to_a_changed_contact_opens_the_identity_sheet(cx: &mut TestAppContext) {
    // The scripted scenario holds Chen, whose identity changed at 500 ms: the
    // header carries the banner, and Call asks for the review instead of
    // placing a call.
    let (handle, shell) = open(cx, "s04_safety");
    advance(cx, 1_000);
    show_context(cx, handle, &shell, "c-chen");
    let chen = with_store(cx, &shell, |s| s.participant(&"p-chen".into()).cloned()).expect("chen");
    assert_eq!(chen.identity, ramflux_desktop_core::IdentityState::Changed);
    assert!(exists(cx, handle, "identity-banner-p-chen"), "the banner");
    let reason = with_store(cx, &shell, |s| {
        ramflux_desktop_ui::workspace::call_blocked(s, &ContextId::new("c-chen"))
    });
    assert_eq!(reason, None, "the gate opens the sheet instead of disabling Call");
    click(cx, handle, "conversation-call");
    assert!(exists(cx, handle, "identity-sheet-text"), "the identity change sheet");
    assert!(
        !bodies(cx, &shell).iter().any(|(m, _)| m == methods::CALL_INVITE),
        "nothing is placed"
    );
}
