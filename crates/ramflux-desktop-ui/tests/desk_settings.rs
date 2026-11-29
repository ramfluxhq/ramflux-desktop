// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Settings presentation on authoritative account facts and host confirmations.
mod common;
use common::*;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{Entity, TestAppContext};
use ramflux_desktop_core::{
    AgentHostState, AgentHostStatus, AgentRefusal, DomainEvent, Listing, SourceStatus,
};
use ramflux_desktop_test::load_fixture;
use ramflux_desktop_ui::{Shell, settings::SettingsSection};

fn show(cx: &mut TestAppContext, shell: &Entity<Shell>, section: SettingsSection) {
    cx.update(|cx| {
        ramflux_desktop_ui::i18n::select_locale("en", cx);
        shell.update(cx, |shell, cx| shell.open_settings_at(section, cx));
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn account_devices_backup_fit_all_widths_and_themes(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    for width in [640., 800., 1024., 1440.] {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let (handle, shell) = open_width(cx, "s09_multi_account_day", width);
            advance(cx, 1000);
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                ramflux_desktop_ui::i18n::select_locale("en", cx);
            });
            for section in
                [SettingsSection::Account, SettingsSection::Devices, SettingsSection::Backup]
            {
                show(cx, &shell, section);
                in_window(cx, handle, |w, _| {
                    for id in ["settings-header", "settings-navigation", "settings-content"] {
                        let bounds = w.find(id).bounds();
                        assert!(
                            f32::from(bounds.origin.x) >= 0.
                                && f32::from(bounds.right()) <= width + 1.,
                            "{id} must fit at {width}"
                        );
                    }
                    if section == SettingsSection::Devices && width == 640. {
                        // This device carries no note about its origin; another
                        // device carries one neutral line, wrapped within the
                        // compact viewport.
                        assert!(
                            w.within("device-dev-laptop-01")
                                .try_find("device-origin-note")
                                .is_none(),
                            "this device shows no origin note"
                        );
                        let note =
                            w.within("device-dev-phone-01").find("device-origin-note").bounds();
                        assert!(
                            note.right() <= gpui_kit::px(width),
                            "the neutral line must wrap within the compact viewport"
                        );
                    }
                    assert!(
                        w.find("settings-close").bounds().bottom() < gpui_kit::px(860.),
                        "close remains reachable"
                    );
                });
            }
        }
    }
}

#[gpui_kit::test]
fn section_navigation_cancels_a_pending_device_confirmation_before_hiding_facts(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 640.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    click_in(cx, handle, "device-dev-phone-01", "revoke");
    assert!(
        strip_open(cx, &shell),
        "source device revocation must require a host-drawn confirmation"
    );
    in_window(cx, handle, |w, _| {
        let strip = w.find("confirm-accept").bounds();
        assert!(
            strip.bottom() <= gpui_kit::px(860.) && strip.size.height > gpui_kit::px(0.),
            "the Confirm button stays in the reserved footer at compact width"
        );
    });
    click(cx, handle, "settings-section-account");
    assert!(
        !strip_open(cx, &shell),
        "pointer section navigation must cancel before hiding the reviewed device"
    );
    in_window(cx, handle, |w, cx| {
        let focused: Vec<_> = w
            .elements()
            .iter()
            .filter(|e| e.focused() == Some(true))
            .map(|e| (e.path().to_vec(), e.label().map(str::to_owned)))
            .collect();
        assert_eq!(
            w.find("settings").focused(),
            Some(true),
            "a pointer section change leaves focus where it was, inside settings: {focused:?}"
        );
        w.press("ctrl-tab", cx);
    });
    assert_eq!(
        cx.update(|cx| shell.read(cx).settings().read(cx).section()),
        SettingsSection::Backup,
        "keyboard navigation follows the same authoritative section selected by pointer"
    );
    assert!(effects(cx, &shell).is_empty(), "navigation cannot authorize revocation");
    click(cx, handle, "settings-section-devices");
    click_in(cx, handle, "device-dev-phone-01", "revoke");
    tap_confirm(cx, handle);
    assert_eq!(
        last_body(cx, &shell, ramflux_desktop_core::methods::DEVICE_REVOKE)
            .get("device_id")
            .and_then(|id| id.as_str()),
        Some("dev-phone-01"),
        "the new confirmation authorizes only its reviewed source device"
    );
    in_window(cx, handle, |w, _| {
        assert_eq!(
            w.find("settings").focused(),
            Some(true),
            "a completed settings confirmation must return focus to its host rather than the obscured workspace"
        )
    });
}

#[gpui_kit::test]
fn device_directory_states_follow_source_and_unknown_origin_stays_cautious(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s09_multi_account_day");
    let mut scenario = load_fixture("s09_multi_account_day").expect("test: source scenario");
    let later_device = scenario
        .timeline
        .iter()
        .find_map(|(_, event)| match event {
            DomainEvent::DeviceUpserted(device) if device.id.as_str() == "dev-phone-01" => {
                Some(device.clone())
            }
            _ => None,
        })
        .expect("test: the scenario lists the phone");
    scenario.timeline.retain(|(_, event)| !matches!(event, DomainEvent::DeviceUpserted(_)));
    scenario.timeline.push((5000, DomainEvent::DeviceUpserted(later_device)));
    scenario.timeline.push((2000, DomainEvent::ListingsLoaded(vec![Listing::Devices])));
    scenario.timeline.push((3000, DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)));
    scenario.timeline.push((4000, DomainEvent::SourceStatusChanged(SourceStatus::Connected)));
    scenario.timeline.push((
        4000,
        DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
            method: "device.list".into(),
            code: ramflux_desktop_core::FailureCode::Transport,
            message: "Device directory disconnected".into(),
        }),
    ));
    scenario.timeline.sort_by_key(|(at, _)| *at);
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&scenario, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    let label =
        in_window(cx, handle, |w, _| w.find("settings-devices-state").label().map(str::to_owned));
    assert_eq!(
        label.as_deref(),
        Some("Loading devices. Waiting for the account's device directory."),
        "no source response means loading, not empty"
    );
    advance(cx, 1000);
    assert!(
        exists(cx, handle, "settings-devices-state"),
        "an empty completed directory has a rendered state"
    );
    assert!(
        !has_label(cx, handle, "Loading devices. Waiting for the account's device directory."),
        "completion ends loading"
    );
    advance(cx, 1000);
    assert!(exists(cx, handle, "settings-offline"), "disconnect exposes cached-data status");
    advance(cx, 1000);
    assert!(
        exists(cx, handle, "settings-last-error"),
        "source failures expose the last settings error"
    );
    assert!(
        has_label(
            cx,
            handle,
            &format!(
                "Last device directory error. {}",
                ramflux_desktop_ui::i18n::tr("backend.failure.generic")
            )
        ),
        "a failed directory has an error state, in plain words, rather than an empty list"
    );
    advance(cx, 1000);
    assert!(
        !exists(cx, handle, "settings-last-error"),
        "a later successful directory answer clears the stale error banner"
    );
    assert!(
        exists(cx, handle, "device-dev-phone-01"),
        "the answered directory replaces the error state"
    );
    let mut scenario = load_fixture("s09_multi_account_day").expect("test: populated source");
    let foreign = serde_json::from_value(serde_json::json!({"id":"foreign-device","account_id":"other-account","label":"Foreign device"})).expect("test: foreign source device");
    scenario.timeline.push((0, DomainEvent::DeviceUpserted(foreign)));
    scenario.timeline.sort_by_key(|(at, _)| *at);
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&scenario, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    assert!(
        exists_in(cx, handle, "device-dev-phone-01", "device-origin-note"),
        "a source device without platform facts says so in one neutral line"
    );
    assert!(
        !exists(cx, handle, "device-foreign-device"),
        "device rows must stay within the active account"
    );
    // The empty source layout keeps the unavailable linking control onscreen.
    let mut empty = scenario.clone();
    empty.timeline.retain(|(_, event)| !matches!(event, DomainEvent::DeviceUpserted(_)));
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&empty, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    in_window(cx, handle, |w, _| {
        assert_eq!(
            w.find("settings-link-device").disabled(),
            Some(true),
            "unsupported pairing cannot generate a code"
        )
    });
}

fn host_status(state: AgentHostState, refusal: Option<AgentRefusal>, nonce: u64) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state,
        prx_version: Some("0.4.2".to_owned()),
        refusal,
        state_dir: None,
        applied: false,
        nonce,
    })
}

/// Feeds the mock daemon a runtime status and lets the panel see it.
fn feed_host(cx: &mut TestAppContext, shell: &Entity<Shell>, event: DomainEvent) {
    let store = store_handle(cx, shell);
    cx.update(|cx| store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(0, event)));
    advance(cx, 100);
}

/// Whether a button is on screen and enabled (`Some(true)`), shown but
/// disabled (`Some(false)`), or not offered (`None`).
fn offered(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    id: &str,
) -> Option<bool> {
    let id = id.to_owned();
    in_window(cx, handle, move |w, _| w.try_find(id).map(|e| e.disabled() != Some(true)))
}

#[gpui_kit::test]
fn the_runtime_panel_offers_each_state_its_actions(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    const CHECK: &str = "agent-runtime-status-check";
    const RESTART: &str = "agent-runtime-restart";
    const STOP: &str = "agent-runtime-stop";
    const UNINSTALL: &str = "agent-runtime-uninstall";
    // (state, [(button, offered and enabled)], the create button's reason shows)
    type Case<'a> = (AgentHostState, [(&'a str, Option<bool>); 4], bool);
    let cases: [Case; 4] = [
        (
            AgentHostState::Running,
            [
                (CHECK, Some(true)),
                (RESTART, Some(true)),
                (STOP, Some(true)),
                (UNINSTALL, Some(true)),
            ],
            false,
        ),
        (
            AgentHostState::Stopped,
            [(CHECK, Some(true)), (RESTART, Some(true)), (STOP, None), (UNINSTALL, Some(true))],
            true,
        ),
        (
            AgentHostState::Unreachable,
            [(CHECK, Some(true)), (RESTART, Some(true)), (STOP, None), (UNINSTALL, Some(true))],
            true,
        ),
        // A runtime that reports "starting" offers the status read, enabled,
        // and nothing else.
        (
            AgentHostState::Starting,
            [(CHECK, Some(true)), (RESTART, None), (STOP, None), (UNINSTALL, None)],
            true,
        ),
    ];
    for (nonce, (state, buttons, runtime_first)) in cases.into_iter().enumerate() {
        feed_host(cx, &shell, host_status(state, None, nonce as u64));
        for (id, expected) in buttons {
            assert_eq!(offered(cx, handle, id), expected, "{state:?}: {id}");
        }
        assert_eq!(
            exists(cx, handle, "agent-create-runtime-first"),
            runtime_first,
            "{state:?}: the create button's reason"
        );
    }
}

#[gpui_kit::test]
fn a_refusal_is_shown_once_and_only_while_it_is_current(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    // A running runtime that did not answer: unreachable, one message, one
    // Restart, no second red block.
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 1));
    for refusal in [AgentRefusal::PrxUnavailable, AgentRefusal::PrxSpawn] {
        feed_host(cx, &shell, host_status(AgentHostState::Running, None, 1));
        feed_host(cx, &shell, host_status(AgentHostState::Running, Some(refusal), 2));
        assert!(exists(cx, handle, "agent-runtime-unreachable"));
        assert!(!exists(cx, handle, "agent-runtime-refusal"), "the failure is shown once");
        assert!(!exists(cx, handle, "agent-runtime-restart-now"), "one Restart button");
        assert!(!exists(cx, handle, "agent-last-failure"), "not repeated under the agents");
        assert_eq!(
            offered(cx, handle, "agent-runtime-stop"),
            None,
            "an unreachable runtime is not stopped"
        );
        assert_eq!(offered(cx, handle, "agent-runtime-restart"), Some(true));
    }
    // A stopped runtime that refuses keeps its state, and shows the refusal.
    feed_host(cx, &shell, host_status(AgentHostState::Stopped, None, 3));
    feed_host(cx, &shell, host_status(AgentHostState::Stopped, Some(AgentRefusal::PrxSpawn), 4));
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
    assert!(exists(cx, handle, "agent-runtime-refusal"), "the refusal is still shown");
    // The stale refusal goes when the runtime answers running.
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 5));
    assert!(!exists(cx, handle, "agent-runtime-refusal"), "a running runtime shows no refusal");
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
}

#[gpui_kit::test]
fn an_unanswered_restart_leaves_starting_on_its_own(cx: &mut TestAppContext) {
    use ramflux_desktop_ui::settings::agents::RESTART_WAIT;
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let store = store_handle(cx, &shell);
    // The runtime hangs on a restart; a status read answers `answer`.
    let script = |cx: &mut TestAppContext, answer: AgentHostState| {
        cx.update(|cx| {
            store.update(cx, |h, _| {
                let agents = h.mock_mut().expect("a mock source").ceremony_mut().agents_mut();
                agents.script_restart_unanswered(true);
                agents.script_host_state(answer);
            })
        });
    };
    for (answer, unreachable) in
        [(AgentHostState::Unreachable, true), (AgentHostState::Running, false)]
    {
        feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
        script(cx, answer);
        click(cx, handle, "agent-runtime-restart");
        // Starting: the status read stays enabled, the rest is not offered.
        assert!(exists(cx, handle, "agent-runtime-status"));
        assert_eq!(offered(cx, handle, "agent-runtime-status-check"), Some(true));
        assert_eq!(offered(cx, handle, "agent-runtime-restart"), None, "{answer:?}: starting");
        assert_eq!(offered(cx, handle, "agent-runtime-uninstall"), None);
        // Nothing has timed out yet.
        cx.executor().advance_clock(RESTART_WAIT - std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            offered(cx, handle, "agent-runtime-restart"),
            None,
            "{answer:?}: still starting"
        );
        // Past the wait the panel leaves Starting, reads the status once, and
        // shows what it found: unreachable, or running when the read is healthy.
        cx.executor().advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        // The status read's answer arrives a moment later.
        advance(cx, 1000);
        assert_eq!(exists(cx, handle, "agent-runtime-unreachable"), unreachable, "{answer:?}");
        assert_eq!(offered(cx, handle, "agent-runtime-restart"), Some(true), "{answer:?}");
    }
}
