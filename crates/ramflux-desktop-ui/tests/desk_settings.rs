// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
        SettingsSection::Appearance,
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
            context_id: None,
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
    // Desktop L1 secondary device hides "Link a new device" and explains it is
    // performed from the primary mobile device.
    let mut empty = scenario.clone();
    empty.timeline.retain(|(_, event)| !matches!(event, DomainEvent::DeviceUpserted(_)));
    cx.update(|cx| store.update(cx, |s, cx| s.load_scenario(&empty, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    assert!(
        !exists(cx, handle, "settings-link-device"),
        "secondary desktop must not show primary-only Link a new device button"
    );
    assert!(
        exists(cx, handle, "settings-link-device-primary-only"),
        "secondary desktop explains that linking new devices happens on mobile"
    );
}

fn host_status(state: AgentHostState, refusal: Option<AgentRefusal>, nonce: u64) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state,
        prx_version: Some("0.4.2".to_owned()),
        refusal,
        state_dir: None,
        applied: false,
        nonce,
        changes_runtime: false,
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
    let cases: [Case; 5] = [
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
        // and nothing else. The create button's reason is not repeated: the
        // status line already says the runtime is starting.
        (
            AgentHostState::Starting,
            [(CHECK, Some(true)), (RESTART, None), (STOP, None), (UNINSTALL, None)],
            false,
        ),
        // No runtime yet: the install form is the next step, not creating.
        (
            AgentHostState::Absent,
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

/// Changes the active account's mock runtime.
fn script_agents(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    f: impl FnOnce(&mut ramflux_desktop_test::mock_agents::MockAgents),
) {
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.update(cx, |h, _| f(h.mock_mut().expect("a mock source").ceremony_mut().agents_mut()))
    });
}

/// Lets the restart the mock runtime held answer now, late: it restarted.
fn answer_held_restart(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    let store = store_handle(cx, shell);
    let event = cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("a mock source").ceremony_mut().agents_mut().answer_held_restart()
        })
    });
    feed_host(cx, shell, event.expect("test: a restart was held"));
}

/// The state directory the owned daemon was told to adopt, if any.
fn adopted(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Option<std::path::PathBuf> {
    cx.update(|cx| {
        shell.read(cx).launcher().read(cx).runtime_state_dir().map(std::path::Path::to_path_buf)
    })
}

/// How many times the owned daemon was restarted to adopt the runtime.
fn adoptions(cx: &mut TestAppContext, shell: &Entity<Shell>) -> u32 {
    cx.update(|cx| shell.read(cx).launcher().read(cx).runtime_adoptions())
}

/// Takes an event from the active account's mock runtime.
fn take_host_event(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    f: impl FnOnce(&mut ramflux_desktop_test::mock_agents::MockAgents) -> Option<DomainEvent>,
) -> DomainEvent {
    let store = store_handle(cx, shell);
    let event = cx.update(|cx| {
        store.update(cx, |h, _| f(h.mock_mut().expect("a mock source").ceremony_mut().agents_mut()))
    });
    event.expect("test: the mock runtime holds that restart")
}

/// A running runtime whose restart hangs; a status read answers running.
fn hanging_restart(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    feed_host(cx, shell, host_status(AgentHostState::Running, None, 0));
    script_agents(cx, shell, |agents| {
        agents.script_restart_unanswered(true);
        agents.script_host_state(AgentHostState::Running);
    });
}

/// Lets the restart's wait run out and the status read sent for it answer.
fn outwait_restart(cx: &mut TestAppContext) {
    use ramflux_desktop_ui::settings::agents::RESTART_WAIT;
    cx.executor().advance_clock(RESTART_WAIT + std::time::Duration::from_secs(1));
    cx.run_until_parked();
    advance(cx, 1000);
}

#[gpui_kit::test]
fn a_restart_that_answers_after_its_wait_still_adopts_the_runtime(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    // The status read answered running; nothing was adopted yet.
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
    assert_eq!(adopted(cx, &shell), None, "a status read adopts nothing");
    // The restart finishes late, applied and running: the owned daemon
    // restarts with the runtime's state directory.
    answer_held_restart(cx, &shell);
    assert_eq!(
        adopted(cx, &shell).as_deref(),
        Some(std::path::Path::new("/mock/prx")),
        "the late restart answer adopts the runtime"
    );
    assert_eq!(adoptions(cx, &shell), 1, "adopted once");
    assert_eq!(offered(cx, handle, "agent-runtime-restart"), Some(true));
}

#[gpui_kit::test]
fn a_status_read_during_a_restart_keeps_the_restart_adoptable(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    assert_eq!(offered(cx, handle, "agent-runtime-restart"), None, "starting");
    // The owner checks the status while the restart runs.
    click(cx, handle, "agent-runtime-status-check");
    advance(cx, 1000);
    assert_eq!(offered(cx, handle, "agent-runtime-restart"), Some(true), "the read answered");
    assert_eq!(adopted(cx, &shell), None);
    // The restart's wait is gone with it: nothing turns unreachable later.
    outwait_restart(cx);
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
    // The restart's own answer arrives and adopts the runtime.
    answer_held_restart(cx, &shell);
    assert_eq!(adopted(cx, &shell).as_deref(), Some(std::path::Path::new("/mock/prx")));
    assert_eq!(adoptions(cx, &shell), 1, "adopted once");
}

#[gpui_kit::test]
fn a_refused_status_read_after_the_wait_leaves_the_runtime_unreachable(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    script_agents(cx, &shell, |agents| {
        agents.script_status_refusal(Some(AgentRefusal::PrxUnavailable));
    });
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    // The read was refused: one warning, and the ways out stay enabled.
    assert!(exists(cx, handle, "agent-runtime-unreachable"));
    assert!(!exists(cx, handle, "agent-runtime-refusal"), "the failure is shown once");
    assert_eq!(offered(cx, handle, "agent-runtime-status-check"), Some(true));
    assert_eq!(offered(cx, handle, "agent-runtime-restart"), Some(true));
    assert_eq!(offered(cx, handle, "agent-runtime-stop"), None);
    // The restart then answers healthy: the warning goes and it adopts.
    answer_held_restart(cx, &shell);
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
    assert_eq!(adopted(cx, &shell).as_deref(), Some(std::path::Path::new("/mock/prx")));
}

#[gpui_kit::test]
fn stop_and_uninstall_run_only_after_the_owner_confirms(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    let held = |cx: &mut TestAppContext| {
        with_store(cx, &shell, |store| store.agent_host().map(|host| host.state))
    };
    for button in ["agent-runtime-stop", "agent-runtime-uninstall"] {
        click(cx, handle, button);
        assert!(strip_open(cx, &shell), "{button} asks for a confirmation");
        advance(cx, 1000);
        assert_eq!(held(cx), Some(AgentHostState::Running), "{button}: nothing ran yet");
        click(cx, handle, "confirm-cancel");
        advance(cx, 1000);
        assert!(!strip_open(cx, &shell));
        assert_eq!(held(cx), Some(AgentHostState::Running), "{button}: declined, nothing ran");
    }
    // Confirmed, the stop runs.
    click(cx, handle, "agent-runtime-stop");
    tap_confirm(cx, handle);
    advance(cx, 1000);
    assert_eq!(held(cx), Some(AgentHostState::Stopped), "the confirmed stop ran");
}

#[gpui_kit::test]
fn an_account_switch_drops_the_restart_the_panel_follows(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let store = store_handle(cx, &shell);
    let other = cx.update(|cx| {
        let handle = store.read(cx);
        let active = handle.active_account().cloned();
        handle.accounts().find(|id| Some(*id) != active.as_ref()).cloned()
    });
    let other = other.expect("test: the scenario has a second account");
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    let starting = ramflux_desktop_ui::i18n::tr("agents.runtime.starting");
    assert!(has_label(cx, handle, &starting), "the restart runs on the first account");
    cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&other, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    assert!(!has_label(cx, handle, &starting), "the other account shows its own runtime");
    // The wait would have run out here: no status read goes out on the other
    // account, and it shows no unreachable runtime it never had.
    outwait_restart(cx);
    assert!(!exists(cx, handle, "agent-runtime-unreachable"));
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().cloned()),
        None,
        "nothing was sent on the other account"
    );
}

#[gpui_kit::test]
fn confirmed_uninstall_after_the_wait_cancels_the_late_restart(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    // The owner uninstalls the runtime and confirms it.
    click(cx, handle, "agent-runtime-uninstall");
    tap_confirm(cx, handle);
    advance(cx, 1000);
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().map(|host| host.state)),
        Some(AgentHostState::Absent),
        "the confirmed uninstall ran"
    );
    // The restart then answers late, running: nothing is adopted and the
    // runtime still shows as absent.
    answer_held_restart(cx, &shell);
    assert_eq!(adoptions(cx, &shell), 0);
    assert_eq!(adopted(cx, &shell), None);
    assert!(has_label(cx, handle, &ramflux_desktop_ui::i18n::tr("agents.runtime.absent")));
}

#[gpui_kit::test]
fn late_restart_and_newer_status_in_one_batch_adopt_once(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    // The restart's late answer and a newer healthy status reach the store
    // in one batch: the panel looks once, after both.
    let late = take_host_event(cx, &shell, |agents| agents.answer_held_restart());
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("a mock source");
            mock.inject(0, late);
            mock.inject(0, host_status(AgentHostState::Running, None, 3));
        })
    });
    advance(cx, 100);
    assert_eq!(adoptions(cx, &shell), 1, "the batch adopts");
    assert_eq!(adopted(cx, &shell).as_deref(), Some(std::path::Path::new("/mock/prx")));
    // Later statuses and a status read adopt nothing more.
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 4));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 5));
    click(cx, handle, "agent-runtime-status-check");
    advance(cx, 1000);
    assert_eq!(adoptions(cx, &shell), 1, "adopted exactly once");
}

#[gpui_kit::test]
fn newer_restart_supersedes_a_late_one(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    // Restart 1 hangs past its wait (the read is 2); restart 3 hangs too.
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    click(cx, handle, "agent-runtime-restart");
    let older = take_host_event(cx, &shell, |agents| agents.answer_held_restart_of(1));
    feed_host(cx, &shell, older);
    assert_eq!(adoptions(cx, &shell), 0, "the older restart was superseded");
    let newer = take_host_event(cx, &shell, |agents| agents.answer_held_restart_of(3));
    feed_host(cx, &shell, newer);
    assert_eq!(adoptions(cx, &shell), 1, "the newer restart adopts");
}

#[gpui_kit::test]
fn late_refused_restart_is_not_adopted(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    let refused =
        take_host_event(cx, &shell, |agents| agents.refuse_held_restart(1, AgentRefusal::PrxSpawn));
    feed_host(cx, &shell, refused);
    assert_eq!(adoptions(cx, &shell), 0);
    assert_eq!(adopted(cx, &shell), None);
    assert!(exists(cx, handle, "agent-runtime-unreachable"), "the failed restart is shown");
}

/// The number of the newest runtime action answered on the active account.
/// The mock answers every action it receives at once (but a held restart),
/// so an action that was not sent leaves this unchanged.
fn newest_answer(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Option<u64> {
    with_store(cx, shell, |store| store.host_newest().map(|host| host.nonce))
}

/// The runtime buttons, each shown but disabled.
fn runtime_buttons_disabled(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    ids: &[&str],
) {
    for id in ids {
        assert_eq!(offered(cx, handle, id), Some(false), "{id} waits for the confirmation");
    }
}

#[gpui_kit::test]
fn a_status_check_while_an_uninstall_awaits_confirmation_is_refused(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    click(cx, handle, "agent-runtime-uninstall");
    assert!(strip_open(cx, &shell), "the uninstall asks for a confirmation");
    runtime_buttons_disabled(
        cx,
        handle,
        &[
            "agent-runtime-status-check",
            "agent-runtime-restart",
            "agent-runtime-stop",
            "agent-runtime-uninstall",
        ],
    );
    // Restart 1 hangs, status read 2 answered; the uninstall is 3. The owner
    // tries to check the status before confirming: nothing goes out.
    assert_eq!(newest_answer(cx, &shell), Some(2));
    click(cx, handle, "agent-runtime-status-check");
    advance(cx, 1000);
    assert_eq!(newest_answer(cx, &shell), Some(2), "no status read while the strip is open");
    assert!(strip_open(cx, &shell), "the uninstall still waits for its answer");
    tap_confirm(cx, handle);
    advance(cx, 1000);
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().map(|host| host.state)),
        Some(AgentHostState::Absent),
        "the confirmed uninstall ran"
    );
    // The late restart is not adopted: the uninstall cancelled it.
    answer_held_restart(cx, &shell);
    assert_eq!(adoptions(cx, &shell), 0);
    assert_eq!(adopted(cx, &shell), None);
    assert!(has_label(cx, handle, &ramflux_desktop_ui::i18n::tr("agents.runtime.absent")));
    assert_eq!(offered(cx, handle, "agent-runtime-status-check"), Some(true), "enabled again");
}

#[gpui_kit::test]
fn a_restart_while_an_uninstall_awaits_confirmation_is_refused(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert!(strip_open(cx, &shell));
    runtime_buttons_disabled(cx, handle, &["agent-runtime-restart"]);
    click(cx, handle, "agent-runtime-restart");
    advance(cx, 1000);
    assert_eq!(newest_answer(cx, &shell), None, "no restart while the strip is open");
    assert_eq!(adoptions(cx, &shell), 0);
    tap_confirm(cx, handle);
    advance(cx, 1000);
    // The uninstall is the first and only runtime action sent.
    assert_eq!(newest_answer(cx, &shell), Some(1), "only the uninstall ran");
    assert_eq!(adoptions(cx, &shell), 0);
    assert!(
        has_label(cx, handle, &ramflux_desktop_ui::i18n::tr("agents.runtime.absent")),
        "the panel shows the uninstall's result"
    );
}

#[gpui_kit::test]
fn a_replaced_install_confirmation_is_declined_and_never_runs(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{Intent, IntentKind};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    feed_host(cx, &shell, host_status(AgentHostState::Absent, None, 0));
    type_into(cx, handle, "agent-runtime-provider", "openai");
    type_into(cx, handle, "agent-runtime-model", "gpt");
    type_into(cx, handle, "agent-runtime-key", "sk-test");
    click(cx, handle, "agent-runtime-install");
    let root = cx.update(|cx| shell.read(cx).root().clone());
    // Which intent the root holds: a runtime action, another one, none.
    let pending = |cx: &mut TestAppContext| {
        cx.update(|cx| match root.read(cx).pending_intent().map(|intent| &intent.kind) {
            Some(IntentKind::AgentRuntime { .. }) => "runtime",
            Some(_) => "other",
            None => "none",
        })
    };
    assert_eq!(pending(cx), "runtime", "the install waits for its confirmation");
    runtime_buttons_disabled(cx, handle, &["agent-runtime-status-check"]);
    // Another confirmation replaces the install's before the owner answers
    // it: the install is declined.
    let other = root.clone();
    in_window(cx, handle, move |window, cx| {
        let kind = IntentKind::RevokeDevice { device_id: "dev-phone-01".into() };
        other.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
    });
    assert_eq!(pending(cx), "other", "the other confirmation replaced the install");
    assert_eq!(
        offered(cx, handle, "agent-runtime-status-check"),
        Some(true),
        "no runtime action waits any more"
    );
    // Confirming the other one does not run the install.
    tap_confirm(cx, handle);
    advance(cx, 1000);
    assert_eq!(newest_answer(cx, &shell), None, "the install never ran");
    assert!(
        !has_label(cx, handle, &ramflux_desktop_ui::i18n::tr("agents.runtime.installing")),
        "the panel does not wait for an install that never ran"
    );
    assert_eq!(offered(cx, handle, "agent-runtime-status-check"), Some(true));
}

#[gpui_kit::test]
fn a_stop_that_replaces_another_confirmation_still_cancels_the_late_restart(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{Intent, IntentKind};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    // Another confirmation is open when the owner presses Stop: the stop
    // replaces it, and the decline the root reports for it is not the stop's.
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, move |window, cx| {
        let kind = IntentKind::RevokeDevice { device_id: "dev-phone-01".into() };
        root.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
    });
    assert!(strip_open(cx, &shell));
    script_agents(cx, &shell, |agents| agents.script_stop_unanswered(true));
    click(cx, handle, "agent-runtime-stop");
    runtime_buttons_disabled(cx, handle, &["agent-runtime-status-check", "agent-runtime-restart"]);
    tap_confirm(cx, handle);
    advance(cx, 1000);
    // The late restart answers before the stop does: the confirmed stop
    // cancelled its adoption.
    answer_held_restart(cx, &shell);
    assert_eq!(adoptions(cx, &shell), 0, "the confirmed stop cancelled the late restart");
    assert_eq!(adopted(cx, &shell), None);
}

#[gpui_kit::test]
fn a_runtime_confirmation_is_declined_when_its_account_is_left_or_locked(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    // The workspace keeps its conversation across the switch below, so
    // nothing but the switch itself can decline the confirmation.
    open_draft_conversation(cx, handle, &shell);
    show(cx, &shell, SettingsSection::Agents);
    let store = store_handle(cx, &shell);
    let root = cx.update(|cx| shell.read(cx).root().clone());
    let pending =
        |cx: &mut TestAppContext| cx.update(|cx| root.read(cx).pending_intent().is_some());
    let other = cx.update(|cx| {
        let handle = store.read(cx);
        let active = handle.active_account().cloned();
        handle.accounts().find(|id| Some(*id) != active.as_ref()).cloned()
    });
    let other = other.expect("test: the scenario has a second account");
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert!(pending(cx), "the uninstall waits for its confirmation");
    // Another account is rendered: the uninstall reviewed for the first one
    // is declined, and nothing can confirm it on the other.
    let context = current_context(cx, &shell);
    cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&other, cx)));
    advance(cx, 1000);
    assert_eq!(current_context(cx, &shell), context, "the switch kept the conversation");
    assert!(!pending(cx), "the switch declined the uninstall");
    assert!(!strip_open(cx, &shell));
    // On the other account, a lock declines it as well.
    show(cx, &shell, SettingsSection::Agents);
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert!(pending(cx), "the uninstall waits for its confirmation");
    lock_active_account(cx, handle, &shell);
    advance(cx, 1000);
    assert!(!pending(cx), "the lock declined the uninstall");
    assert_eq!(newest_answer(cx, &shell), None, "no uninstall ran");
}

#[gpui_kit::test]
fn restart_before_an_account_switch_is_adopted_after_it(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let store = store_handle(cx, &shell);
    let other = cx.update(|cx| {
        let handle = store.read(cx);
        let active = handle.active_account().cloned();
        handle.accounts().find(|id| Some(*id) != active.as_ref()).cloned()
    });
    let other = other.expect("test: the scenario has a second account");
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    // The restart's answer will reach the first account's session after the
    // switch, while that session runs in the background.
    let late = take_host_event(cx, &shell, |agents| agents.answer_held_restart());
    cx.update(|cx| {
        store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(5000, late))
    });
    cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&other, cx)));
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    assert_eq!(adoptions(cx, &shell), 0, "not answered yet");
    advance(cx, 5000);
    assert_eq!(adoptions(cx, &shell), 1, "the answer of the first account's restart adopts");
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().cloned()),
        None,
        "nothing was sent on the other account"
    );
}

#[gpui_kit::test]
fn restart_answered_in_the_background_after_a_switch_is_adopted(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let store = store_handle(cx, &shell);
    let other = cx.update(|cx| {
        let handle = store.read(cx);
        let active = handle.active_account().cloned();
        handle.accounts().find(|id| Some(*id) != active.as_ref()).cloned()
    });
    let other = other.expect("test: the scenario has a second account");
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    // The clock stops, so nothing the foreground publishes reaches the
    // panel: only the background session's own change does, as on a live
    // daemon whose wake drains the sessions without moving time.
    let late = take_host_event(cx, &shell, |agents| agents.answer_held_restart());
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.stop_clock();
            h.mock_mut().expect("a mock source").inject(0, late);
        })
    });
    cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&other, cx)));
    cx.run_until_parked();
    assert_eq!(adoptions(cx, &shell), 0, "not answered yet");
    cx.update(|cx| store.update(cx, |s, cx| s.advance(0, cx)));
    cx.run_until_parked();
    assert_eq!(adoptions(cx, &shell), 1, "the background answer adopts");
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().cloned()),
        None,
        "nothing was sent on the other account"
    );
}

// A confirmation is bound to the session it was raised on.

/// The scenario's account that is not rendered.
fn other_account(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> ramflux_desktop_core::AccountId {
    let store = store_handle(cx, shell);
    let other = cx.update(|cx| {
        let handle = store.read(cx);
        let active = handle.active_account().cloned();
        handle.accounts().find(|id| Some(*id) != active.as_ref()).cloned()
    });
    other.expect("test: the scenario has a second account")
}

/// The rendered account.
fn active_account(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> ramflux_desktop_core::AccountId {
    let store = store_handle(cx, shell);
    cx.update(|cx| store.read(cx).active_account().cloned()).expect("test: an account is rendered")
}

/// Switches the rendered account the way the rail's identity popover does.
fn switch_to(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    account: &ramflux_desktop_core::AccountId,
) {
    let store = store_handle(cx, shell);
    cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(account, cx)));
    cx.run_until_parked();
}

/// The result the inspector recorded for the last intent.
fn last_intent_result(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Option<String> {
    use ramflux_desktop_ui::app::InspectorEntry;
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.read(cx).inspector().entries().rev().find_map(|entry| match entry {
            InspectorEntry::Intent { result, .. } => Some(result.clone()),
            _ => None,
        })
    })
}

/// The number of the runtime action the root holds for a confirmation.
fn pending_runtime(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Option<u64> {
    use ramflux_desktop_core::IntentKind;
    let root = cx.update(|cx| shell.read(cx).root().clone());
    cx.update(|cx| match root.read(cx).pending_intent().map(|intent| &intent.kind) {
        Some(IntentKind::AgentRuntime { nonce, .. }) => Some(*nonce),
        _ => None,
    })
}

/// Whether the root holds any confirmation.
fn pending_any(cx: &mut TestAppContext, shell: &Entity<Shell>) -> bool {
    let root = cx.update(|cx| shell.read(cx).root().clone());
    cx.update(|cx| root.read(cx).pending_intent().is_some())
}

/// The conversation the workspace shows.
fn current_context(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> Option<ramflux_desktop_core::ContextId> {
    let workspace = workspace(cx, shell);
    cx.update(|cx| workspace.read(cx).current_context().cloned())
}

/// The newest runtime answer in one account's own store.
fn newest_answer_of(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    account: &ramflux_desktop_core::AccountId,
) -> Option<u64> {
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.read(cx).account_store(account).and_then(|s| s.host_newest()).map(|h| h.nonce)
    })
}

/// A press of the strip's Confirm (it hides the strip and reports the
/// press), delivered even when the strip is already closed.
fn press_confirm(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    let strip = cx.update(|cx| shell.read(cx).root().read(cx).confirm_strip().clone());
    cx.update(|cx| strip.update(cx, confirm_pressed));
    cx.run_until_parked();
}

/// What the strip does on a press of Confirm.
fn confirm_pressed(
    strip: &mut ramflux_desktop_ui::confirm::ConfirmStrip,
    cx: &mut gpui_kit::Context<ramflux_desktop_ui::confirm::ConfirmStrip>,
) {
    strip.close(cx);
    cx.emit(ramflux_desktop_ui::confirm::ConfirmEvent::Confirmed);
}

/// Opens a draft direct conversation: while it is open the workspace keeps its
/// conversation (`None`) whatever the rendered account holds.
fn open_draft_conversation(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &Entity<Shell>,
) {
    let workspace = workspace(cx, shell);
    in_window(cx, handle, move |window, cx| {
        workspace.update(cx, |w, cx| {
            w.open_conversation_with(
                ramflux_desktop_core::ParticipantId::new("p-draft"),
                window,
                cx,
            );
        });
    });
}

#[gpui_kit::test]
fn a_pending_uninstall_is_declined_by_a_switch_that_keeps_the_conversation(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    open_draft_conversation(cx, handle, &shell);
    show(cx, &shell, SettingsSection::Agents);
    let first = active_account(cx, &shell);
    let other = other_account(cx, &shell);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    click(cx, handle, "agent-runtime-uninstall");
    assert!(strip_open(cx, &shell), "the uninstall asks for a confirmation");
    assert_eq!(pending_runtime(cx, &shell), Some(3), "restart 1, status read 2, uninstall 3");
    // The first account's late restart answer is on its way.
    let late = take_host_event(cx, &shell, |agents| agents.answer_held_restart());
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(3000, late))
    });
    let context = current_context(cx, &shell);
    switch_to(cx, &shell, &other);
    assert_eq!(current_context(cx, &shell), context, "the switch kept the conversation");
    assert_eq!(pending_runtime(cx, &shell), None, "the switch declined the uninstall");
    assert!(!strip_open(cx, &shell));
    assert_eq!(
        last_intent_result(cx, &shell).as_deref(),
        Some("confirmation cancelled: account changed")
    );
    // A stray Confirm sends nothing on either account.
    press_confirm(cx, &shell);
    advance(cx, 1000);
    assert_eq!(newest_answer_of(cx, &shell, &first), Some(2), "no uninstall on the first account");
    assert_eq!(newest_answer_of(cx, &shell, &other), None, "nothing on the other account");
    // The owner had asked for the runtime to go: the late restart does not
    // restart the shared daemon.
    advance(cx, 3000);
    assert_eq!(newest_answer_of(cx, &shell, &first), Some(2), "the restart answered (1 < 2)");
    assert_eq!(adoptions(cx, &shell), 0, "an uninstall dropped by the switch cancels the restart");
    assert_eq!(adopted(cx, &shell), None);
}

#[gpui_kit::test]
fn a_cancelled_uninstall_keeps_the_late_restart(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    hanging_restart(cx, &shell);
    click(cx, handle, "agent-runtime-restart");
    outwait_restart(cx);
    click(cx, handle, "agent-runtime-uninstall");
    assert!(strip_open(cx, &shell));
    // The owner changes their mind on the strip: the restart they asked for
    // still adopts when it answers.
    click(cx, handle, "confirm-cancel");
    advance(cx, 1000);
    assert!(!strip_open(cx, &shell));
    assert_eq!(last_intent_result(cx, &shell).as_deref(), Some("confirmation cancelled"));
    answer_held_restart(cx, &shell);
    assert_eq!(adoptions(cx, &shell), 1, "a cancelled uninstall keeps the restart's adoption");
}

/// Both accounts are members of the family group (its conversation id is
/// the group's, so both stores hold it), the first account shows it, and
/// leaving it waits for the owner's confirmation. Returns the first and the
/// other account.
fn pending_shared_leave(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &Entity<Shell>,
) -> (ramflux_desktop_core::AccountId, ramflux_desktop_core::AccountId) {
    use ramflux_desktop_core::{ContextId, ContextKind, Intent, IntentKind};
    let first = active_account(cx, shell);
    let other = other_account(cx, shell);
    let family = ContextId::new("c-family");
    switch_to(cx, shell, &other);
    let store = store_handle(cx, shell);
    let shared = cx.update(|cx| {
        store
            .read(cx)
            .account_store(&first)
            .and_then(|s| s.context(&family).cloned())
            .expect("test: the first account holds the family group")
    });
    assert_eq!(shared.kind, ContextKind::Group);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut()
                .expect("a mock source")
                .inject(0, ramflux_desktop_core::DomainEvent::ContextUpserted(shared))
        })
    });
    let shared_contact = ramflux_desktop_core::Participant {
        id: ramflux_desktop_core::ParticipantId::new("p-shared"),
        kind: ramflux_desktop_core::ParticipantKind::Human,
        display: "Shared".to_owned(),
        link: ramflux_desktop_core::ContactLink::Accepted,
        identity: ramflux_desktop_core::IdentityState::Verified,
        pending_change: None,
        ai_flag: false,
        kind_claim: ramflux_desktop_core::KindClaim::default(),
        root_source: None,
        contact: true,
        reachable: Some(true),
        name_warnings: ramflux_desktop_core::NameWarnings::default(),
        root_commitment: None,
        voice_call_capable: false,
    };
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("a mock source").inject(
                0,
                ramflux_desktop_core::DomainEvent::ParticipantUpserted(shared_contact.clone()),
            )
        })
    });
    advance(cx, 100);
    switch_to(cx, shell, &first);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut()
                .expect("a mock source")
                .inject(0, ramflux_desktop_core::DomainEvent::ParticipantUpserted(shared_contact))
        })
    });
    advance(cx, 100);
    show_context(cx, handle, shell, "c-family");
    assert_eq!(current_context(cx, shell), Some(family.clone()));
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, move |window, cx| {
        let kind = IntentKind::Contact {
            participant_id: ramflux_desktop_core::ParticipantId::new("p-shared"),
            action: ramflux_desktop_core::ContactAction::Block,
        };
        root.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
    });
    assert!(strip_open(cx, shell), "blocking a contact asks for a confirmation");
    (first, other)
}

/// After a switch away from the account a "Leave group" was reviewed on:
/// the group is still the conversation, the confirmation was declined for
/// the account change, and a stray Confirm sends nothing on any account.
fn assert_leave_declined_by_switch(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    other: &ramflux_desktop_core::AccountId,
) {
    assert_eq!(&active_account(cx, shell), other, "the other account is rendered");
    assert_eq!(
        current_context(cx, shell),
        Some(ramflux_desktop_core::ContextId::new("c-family")),
        "the group stays the conversation"
    );
    assert!(!pending_any(cx, shell), "the switch declined leaving the group");
    assert!(!strip_open(cx, shell));
    assert_eq!(
        last_intent_result(cx, shell).as_deref(),
        Some("confirmation cancelled: account changed")
    );
    press_confirm(cx, shell);
    advance(cx, 1000);
    assert!(
        !effects(cx, shell)
            .iter()
            .any(|label| label == ramflux_desktop_core::methods::CONTACT_BLOCK),
        "no account blocks the contact"
    );
}

#[gpui_kit::test]
fn leave_group_reviewed_on_one_account_is_never_sent_on_another(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    let (_first, other) = pending_shared_leave(cx, handle, &shell);
    // Switch from the rail's identity popover.
    click(cx, handle, "nav-account");
    assert_eq!(other.as_str(), "a-work");
    click(cx, handle, "identity-switch-a-work");
    assert_leave_declined_by_switch(cx, &shell, &other);
}

#[gpui_kit::test]
fn a_palette_switch_declines_the_confirmation(cx: &mut TestAppContext) {
    use ramflux_desktop_ui::i18n::tr_args;
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    let (_first, other) = pending_shared_leave(cx, handle, &shell);
    in_window(cx, handle, |window, cx| {
        window.dispatch_action(Box::new(ramflux_desktop_ui::actions::OpenPalette), cx)
    });
    assert!(cx.update(|cx| shell.read(cx).is_palette_open()));
    assert!(pending_any(cx, &shell), "opening the palette keeps the confirmation");
    let template = tr_args("palette.switch_account", &[("account", "\u{0}")]).to_string();
    let (prefix, suffix) = template.split_once('\u{0}').expect("test: the account placeholder");
    let palette = cx.update(|cx| shell.read(cx).palette().clone());
    let label = cx
        .update(|cx| palette.read(cx).labels())
        .into_iter()
        .find(|label| label.starts_with(prefix) && label.ends_with(suffix))
        .expect("test: the palette offers the other account");
    in_window(cx, handle, move |window, cx| window.input(&label, cx));
    in_window(cx, handle, |window, cx| window.press("enter", cx));
    assert_leave_declined_by_switch(cx, &shell, &other);
}

#[gpui_kit::test]
fn the_schema_gate_switch_declines_the_confirmation(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{DomainEvent, SchemaGate};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    let (first, other) = pending_shared_leave(cx, handle, &shell);
    // The first account turns out to need a reset: the gate's screen
    // replaces the conversation and offers the other account.
    let gate = DomainEvent::SchemaGateChanged {
        account_id: first,
        gate: SchemaGate::ResetRequired,
        generation: Some(0),
    };
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(0, gate)));
    advance(cx, 100);
    assert!(exists(cx, handle, "schema-switch-account"), "the gate offers the other account");
    assert!(pending_any(cx, &shell), "the gate itself keeps the confirmation");
    click(cx, handle, "schema-switch-account");
    assert_leave_declined_by_switch(cx, &shell, &other);
}

#[gpui_kit::test]
fn a_needs_me_switch_declines_the_confirmation(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{AgentRuntimeAction, DomainEvent, IntentKind, MomentId};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    // The rendered account's item has arrived, the other account's not yet.
    advance(cx, 1000);
    let other = other_account(cx, &shell);
    let go = |cx: &mut TestAppContext| {
        in_window(cx, handle, |window, cx| {
            window.dispatch_action(Box::new(ramflux_desktop_ui::actions::GoToNeedsMe), cx)
        })
    };
    go(cx);
    let here = current_context(cx, &shell).expect("test: needs me shows a conversation");
    // The other account gets a request in a conversation of the same id (a
    // group both are in) before its own: needs me moves there next and
    // keeps the conversation.
    let store = store_handle(cx, &shell);
    let (context, moment) = cx.update(|cx| {
        let handle = store.read(cx);
        let mine = handle.store();
        let item = ramflux_desktop_core::selectors::attention(mine)
            .into_iter()
            .next()
            .expect("test: the rendered account needs me");
        let mut moment = mine.moment(&item.moment_id).cloned().expect("test: its moment");
        moment.id = MomentId::new("m-needs-me-here");
        (mine.context(&here).cloned().expect("test: the shown context"), moment)
    });
    switch_to(cx, &shell, &other);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("a mock source");
            mock.inject(0, DomainEvent::ContextUpserted(context));
            mock.inject(0, DomainEvent::MomentAdded(Box::new(moment)));
        })
    });
    advance(cx, 100);
    let first = cx.update(|cx| store.read(cx).accounts().find(|id| **id != other).cloned());
    switch_to(cx, &shell, &first.expect("test: the first account"));
    show_context(cx, handle, &shell, here.as_str());
    go(cx);
    assert_eq!(current_context(cx, &shell), Some(here.clone()), "still the first item");
    // A confirmation on the first account, then needs me moves on.
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, move |window, cx| {
        let kind = IntentKind::AgentRuntime {
            action: AgentRuntimeAction::Uninstall,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce: 1,
            confirmed_path: None,
        };
        root.update(cx, |root, cx| root.submit_secret(kind, window, cx));
    });
    assert!(pending_any(cx, &shell), "the uninstall waits for its confirmation");
    go(cx);
    assert_eq!(active_account(cx, &shell), other, "needs me switched the account");
    assert_eq!(current_context(cx, &shell), Some(here), "and kept the conversation");
    assert!(!pending_any(cx, &shell), "the switch declined the uninstall");
    assert!(!strip_open(cx, &shell));
    assert_eq!(
        last_intent_result(cx, &shell).as_deref(),
        Some("confirmation cancelled: account changed")
    );
    press_confirm(cx, &shell);
    advance(cx, 1000);
    assert_eq!(newest_answer(cx, &shell), None, "no uninstall on the other account");
}

#[gpui_kit::test]
fn confirm_racing_a_switch_is_declined_at_confirm(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let first = active_account(cx, &shell);
    let other = other_account(cx, &shell);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert_eq!(pending_runtime(cx, &shell), Some(1));
    // Confirm is pressed and the account switches in the same turn: the
    // confirmation is handled while the other account is already rendered
    // and before the store's change reaches the root.
    let store = store_handle(cx, &shell);
    let strip = cx.update(|cx| shell.read(cx).root().read(cx).confirm_strip().clone());
    cx.update(|cx| {
        strip.update(cx, confirm_pressed);
        store.update(cx, |s, cx| s.set_active_account(&other, cx));
    });
    advance(cx, 1000);
    assert_eq!(
        last_intent_result(cx, &shell).as_deref(),
        Some("confirmation cancelled: account changed")
    );
    assert_eq!(pending_runtime(cx, &shell), None);
    assert!(!strip_open(cx, &shell));
    assert_eq!(newest_answer_of(cx, &shell, &first), None, "no uninstall on the first account");
    assert_eq!(newest_answer_of(cx, &shell, &other), None, "no uninstall on the other account");
    show(cx, &shell, SettingsSection::Agents);
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    assert_eq!(
        offered(cx, handle, "agent-runtime-status-check"),
        Some(true),
        "the panel waits for no confirmation"
    );
}

#[gpui_kit::test]
fn dispatch_bound_refuses_a_stale_binding(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{ConfirmationIssuer, Intent, IntentKind};
    use ramflux_desktop_ui::app::DispatchOutcome;
    let _locale = locale_guard();
    let (_handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    let other = other_account(cx, &shell);
    let store = store_handle(cx, &shell);
    let binding = cx.update(|cx| store.read(cx).binding()).expect("test: a session");
    assert_eq!(cx.update(|cx| store.read(cx).binding_lost(&binding)), None, "it holds");
    switch_to(cx, &shell, &other);
    let issuer = ConfirmationIssuer::new();
    let intent = Intent::human(IntentKind::RevokeDevice { device_id: "dev-phone-01".into() })
        .confirmed_by_human(issuer.issue_tap());
    let outcome = cx.update(|cx| store.update(cx, |s, cx| s.dispatch_bound(intent, &binding, cx)));
    assert!(matches!(outcome, DispatchOutcome::SessionChanged), "{outcome:?}");
    assert!(
        !effects(cx, &shell)
            .iter()
            .any(|label| label == ramflux_desktop_core::methods::DEVICE_REVOKE),
        "nothing was sent on the other account"
    );
}

#[gpui_kit::test]
fn a_pending_confirmation_is_declined_when_its_account_locks_in_place(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{AccountId, AppLock, AppLockState, DomainEvent};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let first = active_account(cx, &shell);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert_eq!(pending_runtime(cx, &shell), Some(1));
    // The app lock engages while the window keeps rendering the account.
    let lock = DomainEvent::AppLockChanged {
        account_id: AccountId::new(first.as_str()),
        lock: AppLock { enabled: true, state: AppLockState::Locked, ..AppLock::default() },
    };
    let store = store_handle(cx, &shell);
    cx.update(|cx| store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(0, lock)));
    advance(cx, 100);
    assert_eq!(active_account(cx, &shell), first, "the account is still rendered");
    assert_eq!(pending_runtime(cx, &shell), None, "the lock declined the uninstall");
    assert!(!strip_open(cx, &shell));
    assert_eq!(
        last_intent_result(cx, &shell).as_deref(),
        Some("confirmation cancelled: account locked")
    );
    press_confirm(cx, &shell);
    advance(cx, 1000);
    assert_eq!(newest_answer_of(cx, &shell, &first), None, "no uninstall ran");
}

#[gpui_kit::test]
fn an_unrelated_store_change_keeps_the_confirmation(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{DomainEvent, MomentId};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert_eq!(pending_runtime(cx, &shell), Some(1));
    // A message arrives in a conversation of the same account.
    let mut moment =
        with_store(cx, &shell, |store| store.moment(&MomentId::new("m-fam-1")).cloned())
            .expect("test: the family conversation has a message");
    moment.id = MomentId::new("m-unrelated");
    let message = DomainEvent::MomentAdded(Box::new(moment));
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |h, _| h.mock_mut().expect("a mock source").inject(0, message))
    });
    advance(cx, 1000);
    assert_eq!(pending_runtime(cx, &shell), Some(1), "the uninstall still waits");
    assert!(strip_open(cx, &shell));
    tap_confirm(cx, handle);
    advance(cx, 1000);
    assert_eq!(
        with_store(cx, &shell, |store| store.agent_host().map(|host| host.state)),
        Some(AgentHostState::Absent),
        "the confirmed uninstall ran on its own account"
    );
}

#[gpui_kit::test]
fn runtime_handlers_do_nothing_while_a_confirmation_is_pending(cx: &mut TestAppContext) {
    use ramflux_desktop_core::AgentRuntimeAction;
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    click(cx, handle, "agent-runtime-uninstall");
    assert_eq!(pending_runtime(cx, &shell), Some(1));
    let panel = cx.update(|cx| shell.read(cx).settings().read(cx).agents_panel().clone());
    for action in
        [AgentRuntimeAction::Restart, AgentRuntimeAction::Status, AgentRuntimeAction::Stop]
    {
        let panel = panel.clone();
        let sent = in_window(cx, handle, move |window, cx| {
            panel.update(cx, |p, cx| p.press_runtime_for_test(action, window, cx))
        });
        assert_eq!(sent, None, "{action:?} is not sent while the uninstall waits");
    }
    let install = panel.clone();
    in_window(cx, handle, move |window, cx| {
        install.update(cx, |p, cx| p.install_runtime_for_test(window, cx));
    });
    advance(cx, 1000);
    assert_eq!(pending_runtime(cx, &shell), Some(1), "the uninstall still waits, unreplaced");
    assert_eq!(newest_answer(cx, &shell), None, "no runtime action went out");
    assert_eq!(adoptions(cx, &shell), 0);
}

#[gpui_kit::test]
fn the_panel_never_keeps_waiting_for_a_confirmation_that_ended(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{Intent, IntentKind};
    const BUTTONS: [&str; 3] =
        ["agent-runtime-status-check", "agent-runtime-restart", "agent-runtime-stop"];
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    script_agents(cx, &shell, |agents| agents.script_host_state(AgentHostState::Running));
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    let root = cx.update(|cx| shell.read(cx).root().clone());
    let revoke_then_stop = |cx: &mut TestAppContext| {
        let other = root.clone();
        in_window(cx, handle, move |window, cx| {
            let kind = IntentKind::RevokeDevice { device_id: "dev-phone-01".into() };
            other.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
        });
        // Stop replaces the other confirmation; the decline reported for
        // that one is not the stop's, and the panel keeps waiting.
        click(cx, handle, "agent-runtime-stop");
        assert!(pending_runtime(cx, &shell).is_some(), "the stop waits for its confirmation");
        runtime_buttons_disabled(cx, handle, &BUTTONS);
    };
    // The owner cancels the stop.
    revoke_then_stop(cx);
    click(cx, handle, "confirm-cancel");
    advance(cx, 100);
    assert!(!strip_open(cx, &shell));
    for id in BUTTONS {
        assert_eq!(offered(cx, handle, id), Some(true), "{id}: the cancel reached the panel");
    }
    // The stop is dropped without an answer (the page changes) while the
    // account and its session stay.
    revoke_then_stop(cx);
    show(cx, &shell, SettingsSection::Account);
    show(cx, &shell, SettingsSection::Agents);
    feed_host(cx, &shell, host_status(AgentHostState::Running, None, 0));
    assert!(!pending_any(cx, &shell));
    for id in BUTTONS {
        assert_eq!(offered(cx, handle, id), Some(true), "{id}: the drop reached the panel");
    }
    assert_eq!(newest_answer(cx, &shell), None, "no stop was sent");
}

#[gpui_kit::test]
fn live_catalog_from_rfd_overrides_local_prx_lookup_failure_and_completes_wizard(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{AgentCatalog, CatalogModel};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    // Simulate local prx binary lookup returning prx_path_unsafe while rfd
    // already serves a live agent.catalog.
    feed_host(
        cx,
        &shell,
        host_status(AgentHostState::Unknown, Some(AgentRefusal::PrxPathUnsafe), 1),
    );
    feed_host(
        cx,
        &shell,
        DomainEvent::AgentCatalogLoaded(AgentCatalog {
            prx_version: "0.8.171".to_owned(),
            revision: "rev-1".to_owned(),
            models: vec![
                CatalogModel {
                    provider: "anthropic".to_owned(),
                    model: "claude-sonnet".to_owned(),
                    credentials_ready: false,
                },
                CatalogModel {
                    provider: "openai".to_owned(),
                    model: "gpt-4o".to_owned(),
                    credentials_ready: true,
                },
            ],
            tools: Vec::new(),
            default_autonomy: "full".to_owned(),
            reserved_names: Vec::new(),
        }),
    );
    assert!(
        !exists(cx, handle, "agent-runtime-refusal"),
        "live rfd catalog suppresses local prx_path_unsafe error banner"
    );
    assert!(
        !exists(cx, handle, "agent-create-runtime-first"),
        "create agent is not blocked when rfd catalog is live"
    );
    assert!(!exists(cx, handle, "agent-unavailable"), "no developer unavailable dump in settings");
    assert!(!exists(cx, handle, "agent-runtime-update"), "no signed-update unavailable footnote");
    // Walk through all 5 steps of the Create Agent wizard.
    click(cx, handle, "agent-create");
    assert!(exists(cx, handle, "agent-wizard"));
    type_into(cx, handle, "agent-wizard-name", "Helper");
    type_into(cx, handle, "agent-wizard-responsibility", "Summarize daily updates");
    click(cx, handle, "agent-wizard-glyph-spark");
    click(cx, handle, "agent-wizard-tone-teal");
    click(cx, handle, "agent-wizard-next");
    // Step 2: ready model is sorted first (index 0) and selectable.
    assert!(exists(cx, handle, "agent-wizard-models"));
    assert_eq!(offered(cx, handle, "agent-wizard-model-0"), Some(true));
    assert_eq!(offered(cx, handle, "agent-wizard-model-1"), Some(false));
    click(cx, handle, "agent-wizard-model-0");
    click(cx, handle, "agent-wizard-next");
    // Step 3: capabilities.
    click(cx, handle, "agent-wizard-tools-all");
    type_into(cx, handle, "agent-wizard-turns", "4");
    type_into(cx, handle, "agent-wizard-cost", "500");
    click(cx, handle, "agent-wizard-next");
    // Step 4: conversations.
    click(cx, handle, "agent-wizard-next");
    // Step 5: review renders all 8 rows and enables Create.
    assert!(exists(cx, handle, "agent-wizard-review"));
    assert!(exists(cx, handle, "agent-review-name"));
    assert_eq!(offered(cx, handle, "agent-wizard-create"), Some(true));
}

#[gpui_kit::test]
fn link_new_device_button_opens_and_closes_native_pairing_modal(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{AccountId, Device, DeviceId};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    // Secondary desktop does not show the primary-only Link a new device button.
    assert!(!exists(cx, handle, "settings-link-device"));
    assert!(exists(cx, handle, "settings-link-device-primary-only"));

    // When this device is marked primary, Link a new device is shown and opens the modal.
    let account_id = with_store(cx, &shell, |s| {
        s.bound_account().cloned().or_else(|| s.accounts().next().map(|a| a.id.clone()))
    })
    .expect("account");
    feed_host(
        cx,
        &shell,
        DomainEvent::DeviceUpserted(Device {
            id: DeviceId::new("dev-primary-local"),
            account_id: AccountId::new(account_id.as_str()),
            label: "Primary".to_owned(),
            this_device: true,
            is_primary: true,
            revoked: false,
            linked_at: None,
            last_seen: None,
            platform: None,
        }),
    );
    assert_eq!(offered(cx, handle, "settings-link-device"), Some(true));
    assert!(!exists(cx, handle, "device-pairing-dialog"));

    click(cx, handle, "settings-link-device");
    assert!(
        exists(cx, handle, "device-pairing-dialog"),
        "clicking Link a new device opens the native pairing modal"
    );
    assert!(exists(cx, handle, "pairing-preparing"));

    click(cx, handle, "pairing-cancel");
    assert!(
        !exists(cx, handle, "device-pairing-dialog"),
        "clicking Cancel closes the native pairing modal"
    );
}

#[gpui_kit::test]
fn agent_wizard_with_many_models_keeps_navigation_visible_and_filters_search(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{AgentCatalog, CatalogModel};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    let mut models: Vec<CatalogModel> = (0..60)
        .map(|i| CatalogModel {
            provider: "openrouter".to_owned(),
            model: format!("vendor/model-{i:03}"),
            credentials_ready: true,
        })
        .collect();
    models.push(CatalogModel {
        provider: "anthropic".to_owned(),
        model: "claude-sonnet-4".to_owned(),
        credentials_ready: true,
    });
    feed_host(
        cx,
        &shell,
        DomainEvent::AgentCatalogLoaded(AgentCatalog {
            prx_version: "0.8.171".to_owned(),
            revision: "rev-many".to_owned(),
            models,
            tools: Vec::new(),
            default_autonomy: "full".to_owned(),
            reserved_names: Vec::new(),
        }),
    );

    click(cx, handle, "agent-create");
    type_into(cx, handle, "agent-wizard-name", "Scout");
    type_into(cx, handle, "agent-wizard-responsibility", "Research assistant");
    click(cx, handle, "agent-wizard-glyph-spark");
    click(cx, handle, "agent-wizard-tone-teal");
    click(cx, handle, "agent-wizard-next");

    assert!(exists(cx, handle, "agent-wizard-models"));
    assert!(exists(cx, handle, "agent-wizard-model-search"));
    in_window(cx, handle, |w, _| {
        let list_bounds = w.find("agent-wizard-models").bounds();
        let next_bounds = w.find("agent-wizard-next").bounds();
        assert!(
            f32::from(list_bounds.size.height) <= 340.0,
            "model list must be height-bounded, got {:?}",
            list_bounds.size.height
        );
        assert!(
            f32::from(next_bounds.origin.y + next_bounds.size.height) < 1200.0,
            "Next button must not be pushed thousands of pixels off-screen, got {:?}",
            next_bounds
        );
    });

    type_into(cx, handle, "agent-wizard-model-search", "claude-sonnet-4");
    click(cx, handle, "agent-wizard-model-0");
    click(cx, handle, "agent-wizard-next");
    assert!(
        exists(cx, handle, "agent-wizard-tools-all"),
        "filtered selection + Next advances to Capabilities step"
    );
}

#[gpui_kit::test]
fn agent_wizard_step_five_waits_for_confirmation_and_isolates_creation_errors(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{AgentCatalog, CatalogModel, EffectFailure, FailureCode, methods};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    feed_host(
        cx,
        &shell,
        DomainEvent::AgentCatalogLoaded(AgentCatalog {
            prx_version: "0.8.171".to_owned(),
            revision: "rev-step5".to_owned(),
            models: vec![CatalogModel {
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
                credentials_ready: true,
            }],
            tools: Vec::new(),
            default_autonomy: "full".to_owned(),
            reserved_names: Vec::new(),
        }),
    );

    click(cx, handle, "agent-create");
    type_into(cx, handle, "agent-wizard-name", "Helper");
    type_into(cx, handle, "agent-wizard-responsibility", "Daily summary");
    click(cx, handle, "agent-wizard-glyph-spark");
    click(cx, handle, "agent-wizard-tone-teal");
    click(cx, handle, "agent-wizard-next");
    click(cx, handle, "agent-wizard-model-0");
    click(cx, handle, "agent-wizard-next");
    click(cx, handle, "agent-wizard-tools-all");
    type_into(cx, handle, "agent-wizard-turns", "4");
    type_into(cx, handle, "agent-wizard-cost", "500");
    click(cx, handle, "agent-wizard-next");
    click(cx, handle, "agent-wizard-next");
    assert!(exists(cx, handle, "agent-wizard-review"));

    // Clicking Create opens the confirmation strip with clear agent context
    // and does NOT prematurely switch to "Sending the request...".
    click(cx, handle, "agent-wizard-create");
    assert!(strip_open(cx, &shell), "confirmation strip opens on Create");
    assert!(
        !exists(cx, handle, "agent-wizard-result"),
        "spinner must not appear before confirmation is accepted"
    );
    assert!(exists(cx, handle, "agent-wizard-review"));
    in_window(cx, handle, |w, _| {
        let label = w.find("confirm-strip").label().unwrap_or_default().to_owned();
        assert!(
            label.contains("Create agent Helper?"),
            "confirmation strip must describe the agent being created, got: {label}"
        );
    });

    // Cancelling confirmation leaves the wizard cleanly on Review.
    click(cx, handle, "confirm-cancel");
    advance(cx, 100);
    assert!(!strip_open(cx, &shell));
    assert!(!exists(cx, handle, "agent-wizard-result"));
    assert_eq!(offered(cx, handle, "agent-wizard-create"), Some(true));

    // Confirming switches to the sending state; a creation failure renders ONLY
    // inside the wizard and does not duplicate or leak to Settings/StatusStrip.
    click(cx, handle, "agent-wizard-create");
    click(cx, handle, "confirm-accept");
    advance(cx, 100);
    assert!(exists(cx, handle, "agent-wizard-result"));

    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_CREATE.to_owned(),
            code: FailureCode::Daemon("AgentRefused".to_owned()),
            message: "backend.agent.custody_unknown".to_owned(),
            context_id: None,
        }),
    );
    assert!(exists(cx, handle, "agent-wizard-result"));
    assert!(
        !exists(cx, handle, "settings-last-error"),
        "wizard creation error must not duplicate in Settings top banner"
    );
    assert!(
        !exists(cx, handle, "agent-last-failure"),
        "wizard creation error must not duplicate in Agents roster panel"
    );
    // Closing Settings must not leak the agent.create error onto StatusStrip.
    click(cx, handle, "settings-close");
    advance(cx, 100);
    assert!(
        !exists(cx, handle, "status-failure"),
        "wizard creation error must not leak onto workspace StatusStrip"
    );
}

#[gpui_kit::test]
fn account_hides_username_claim_form_when_directory_unavailable(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Account);
    feed_host(
        cx,
        &shell,
        DomainEvent::UsernameStatusUpdated(ramflux_desktop_core::UsernameStatus::Unavailable(
            "directory_unavailable".to_owned(),
        )),
    );
    assert!(exists(cx, handle, "account-username-claim"));
    assert!(
        !exists(cx, handle, "username-name"),
        "username input must be hidden when directory is unavailable"
    );
    assert!(
        !exists(cx, handle, "settings-username-claim"),
        "claim submit button must be hidden when directory is unavailable"
    );
}

#[gpui_kit::test]
fn settings_error_banner_has_working_dismiss_button(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{EffectFailure, FailureCode};
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Devices);
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: "device.revoke".to_owned(),
            code: FailureCode::Transport,
            message: "transport error: connection reset".to_owned(),
            context_id: None,
        }),
    );
    assert!(exists(cx, handle, "settings-last-error"));
    assert!(exists(cx, handle, "settings-last-error-dismiss"));
    click(cx, handle, "settings-last-error-dismiss");
    assert!(
        !exists(cx, handle, "settings-last-error"),
        "dismiss button closes the Settings top error banner"
    );
}

#[gpui_kit::test]
fn settings_account_offers_unlink_and_remove_local_with_single_tap_confirm_and_offline_fallback(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{EffectFailure, FailureCode, methods};
    let _locale = locale_guard();
    let (handle, shell) = open_at(
        cx,
        ramflux_desktop_ui::shell::ShellOptions::for_scenario("s09_multi_account_day", true),
        1024.,
        2200.,
    );
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Account);

    // Desktop L1 Account Settings exposes Unlink this device and Remove local data,
    // with zero Delete Account button and zero 24-word recovery phrase input.
    assert!(exists(cx, handle, "account-this-device"));
    assert!(exists(cx, handle, "settings-unlink-self"));
    assert!(exists(cx, handle, "settings-remove-local"));
    assert!(!exists(cx, handle, "settings-delete-account"));
    assert!(!exists(cx, handle, "username-phrase"));

    // Clicking Unlink this device opens the single-tap confirmation strip.
    click(cx, handle, "settings-unlink-self");
    assert!(exists(cx, handle, "confirm-strip"));
    assert!(exists(cx, handle, "confirm-cancel"));
    assert!(exists(cx, handle, "confirm-accept"));
    click(cx, handle, "confirm-cancel");
    assert!(!exists(cx, handle, "confirm-strip"));

    // Clicking Remove local data also opens a single-tap confirmation strip.
    click(cx, handle, "settings-remove-local");
    assert!(exists(cx, handle, "confirm-strip"));
    assert!(exists(cx, handle, "confirm-cancel"));
    assert!(exists(cx, handle, "confirm-accept"));
    click(cx, handle, "confirm-cancel");
    assert!(!exists(cx, handle, "confirm-strip"));

    // Offline unlink failure surfaces Retry + Remove local data fallback buttons.
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::DEVICE_UNLINK_SELF.to_owned(),
            code: FailureCode::Daemon("NetworkUnreachable".to_owned()),
            message: "home_node_unreachable".to_owned(),
            context_id: None,
        }),
    );
    assert!(exists(cx, handle, "account-unlink-error"));
    assert!(exists(cx, handle, "settings-unlink-self-retry"));
    assert!(exists(cx, handle, "settings-unlink-self-force-local"));
}

#[gpui_kit::test]
fn settings_about_exposes_version_and_legal_support_links(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Account);
    assert!(
        !exists(cx, handle, "settings-section-integrations"),
        "Integrations entry is hidden from the settings navigation sidebar"
    );
    for _ in 0..SettingsSection::ALL.len() {
        in_window(cx, handle, |w, cx| w.press("ctrl-tab", cx));
        assert_ne!(
            cx.update(|cx| shell.read(cx).settings().read(cx).section()),
            SettingsSection::Integrations,
            "keyboard section cycling skips hidden Integrations section"
        );
    }
    assert!(
        exists(cx, handle, "settings-section-aura"),
        "Aura voice runtime has its own dedicated entry in the settings sidebar"
    );
    click(cx, handle, "settings-section-aura");
    assert_eq!(
        cx.update(|cx| shell.read(cx).settings().read(cx).section()),
        SettingsSection::Aura,
        "sidebar Aura entry opens the dedicated Aura section"
    );
    assert!(exists(cx, handle, "aura-runtime-card"));
    show(cx, &shell, SettingsSection::Agents);
    assert!(
        !exists(cx, handle, "aura-runtime-card"),
        "Agents settings page must not embed the Aura voice runtime card"
    );
    assert!(exists(cx, handle, "settings-section-about"));
    click(cx, handle, "settings-section-about");
    assert_eq!(
        cx.update(|cx| shell.read(cx).settings().read(cx).section()),
        SettingsSection::About,
        "sidebar About entry opens the About section"
    );
    assert!(exists(cx, handle, "settings-about"));
    assert!(exists(cx, handle, "about-version-row"));
    for (id, expected_label) in [
        ("about-link-privacy", "Privacy Policy"),
        ("about-link-terms", "Terms of Use"),
        ("about-link-support", "Support"),
    ] {
        let label = in_window(cx, handle, |w, _| w.find(id).label().map(str::to_owned));
        assert_eq!(
            label.as_deref(),
            Some(expected_label),
            "{id} exposes its localized accessible label"
        );
    }
}

#[gpui_kit::test]
fn external_openprx_hides_mutating_actions_and_blocks_handlers(cx: &mut TestAppContext) {
    use ramflux_desktop_core::AgentRuntimeAction;
    let _locale = locale_guard();
    let Some(external_dir) = ramflux_desktop_sdk::prx_host::external_openprx_state_dir() else {
        return;
    };
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);

    let mut status = AgentHostStatus::unknown();
    status.state = AgentHostState::Running;
    status.prx_version = Some("0.9.27".to_owned());
    status.state_dir = Some(external_dir);
    status.nonce = 1;
    feed_host(cx, &shell, DomainEvent::AgentHostUpdated(status));

    assert!(exists(cx, handle, "agent-runtime-external-note"));
    assert_eq!(offered(cx, handle, "agent-runtime-status-check"), Some(true));
    assert_eq!(
        offered(cx, handle, "agent-runtime-restart"),
        None,
        "Restart must be hidden for external ~/.openprx"
    );
    assert_eq!(
        offered(cx, handle, "agent-runtime-stop"),
        None,
        "Stop must be hidden for external ~/.openprx"
    );
    assert_eq!(
        offered(cx, handle, "agent-runtime-uninstall"),
        None,
        "Uninstall must be hidden for external ~/.openprx"
    );
    assert!(!exists(cx, handle, "agent-runtime-install"));

    // Defense in depth: invoking handlers directly past hidden buttons must dispatch nothing.
    let agents_panel = cx.update(|cx| shell.read(cx).settings().read(cx).agents_panel().clone());
    for action in
        [AgentRuntimeAction::Restart, AgentRuntimeAction::Stop, AgentRuntimeAction::Uninstall]
    {
        let sent = in_window(cx, handle, |window, cx| {
            agents_panel.update(cx, |panel, cx| panel.press_runtime_for_test(action, window, cx))
        });
        assert_eq!(sent, None, "mutating {action:?} must be refused for external ~/.openprx");
    }
    in_window(cx, handle, |window, cx| {
        agents_panel.update(cx, |panel, cx| panel.install_runtime_for_test(window, cx));
    });
    assert!(!strip_open(cx, &shell), "no mutating confirmation may open for external ~/.openprx");
    assert_eq!(pending_runtime(cx, &shell), None);
}

#[gpui_kit::test]
fn agent_wizard_enforces_core_limit_bounds_in_capabilities_step(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s09_multi_account_day", 1024.);
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);
    feed_host(
        cx,
        &shell,
        DomainEvent::AgentCatalogLoaded(ramflux_desktop_core::AgentCatalog {
            prx_version: "0.9.27".to_owned(),
            revision: "rev-limits".to_owned(),
            models: vec![ramflux_desktop_core::CatalogModel {
                provider: "anthropic".to_owned(),
                model: "claude-sonnet-4".to_owned(),
                credentials_ready: true,
            }],
            tools: Vec::new(),
            default_autonomy: "full".to_owned(),
            reserved_names: Vec::new(),
        }),
    );

    // Negative controls: turns > 1024, cost == 0, cost > 1_000_000_000 must stay on Capabilities.
    for (turns, cost) in [("1025", "500"), ("4", "0"), ("4", "1000000001")] {
        click(cx, handle, "agent-create");
        type_into(cx, handle, "agent-wizard-name", "BoundsBot");
        type_into(cx, handle, "agent-wizard-responsibility", "Checks bounds");
        click(cx, handle, "agent-wizard-glyph-spark");
        click(cx, handle, "agent-wizard-tone-teal");
        click(cx, handle, "agent-wizard-next");
        click(cx, handle, "agent-wizard-model-0");
        click(cx, handle, "agent-wizard-next");
        click(cx, handle, "agent-wizard-tools-all");
        type_into(cx, handle, "agent-wizard-turns", turns);
        type_into(cx, handle, "agent-wizard-cost", cost);
        click(cx, handle, "agent-wizard-next");
        assert!(
            exists(cx, handle, "agent-wizard-turns"),
            "invalid limits ({turns}, {cost}) must stay on Capabilities step"
        );
        click(cx, handle, "agent-wizard-cancel");
    }

    // Positive boundary control: exact core upper bounds (1024, 1000000000) advance to Conversations.
    click(cx, handle, "agent-create");
    type_into(cx, handle, "agent-wizard-name", "BoundsBot");
    type_into(cx, handle, "agent-wizard-responsibility", "Checks bounds");
    click(cx, handle, "agent-wizard-glyph-spark");
    click(cx, handle, "agent-wizard-tone-teal");
    click(cx, handle, "agent-wizard-next");
    click(cx, handle, "agent-wizard-model-0");
    click(cx, handle, "agent-wizard-next");
    click(cx, handle, "agent-wizard-tools-all");
    type_into(cx, handle, "agent-wizard-turns", "1024");
    type_into(cx, handle, "agent-wizard-cost", "1000000000");
    click(cx, handle, "agent-wizard-next");
    assert!(
        !exists(cx, handle, "agent-wizard-turns"),
        "exact core upper bounds (1024, 1000000000) must advance past Capabilities"
    );
}

#[gpui_kit::test]
fn settings_conflict_stays_scoped_and_edit_forms_preserve_input_on_failure(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{EffectFailure, FailureCode, methods};
    let _locale = locale_guard();
    let (handle, shell) = open_at(
        cx,
        ramflux_desktop_ui::shell::ShellOptions::for_scenario("s09_multi_account_day", true),
        1024.,
        2200.,
    );
    advance(cx, 1000);
    show(cx, &shell, SettingsSection::Agents);

    let owner = with_store(cx, &shell, |s| {
        s.bound_account()
            .cloned()
            .or_else(|| s.accounts().next().map(|a| a.id.clone()))
            .expect("owner")
    });
    let make_agent = |anchor: &str, name: &str| ramflux_desktop_core::AgentRecord {
        agent_anchor: anchor.to_owned(),
        custodian_anchor: owner.as_str().to_owned(),
        persona: ramflux_desktop_core::AgentPersona {
            name: name.to_owned(),
            avatar: "preset:spark:teal".to_owned(),
            responsibility: "Helps".to_owned(),
        },
        lifecycle: ramflux_desktop_core::AgentLifecycle::Active,
        access: ramflux_desktop_core::AgentAccess::owner_only(),
        role: "named".to_owned(),
        base: serde_json::json!({"id": format!("base-{anchor}")}),
        runtime_name: format!("a_{anchor}"),
        settings: Some(ramflux_desktop_core::AgentSettings {
            provider: "anthropic".to_owned(),
            model: "claude-sonnet-4".to_owned(),
            autonomy: "full".to_owned(),
            prompt: None,
            tools: Vec::new(),
            enabled: true,
            max_concurrent_turns: Some(2),
            max_cost_per_day_cents: Some(500),
            revision: Some("rev-1".to_owned()),
            voice_enabled: false,
            voice_preset: None,
        }),
        voice_call_capable: false,
    };
    let agent_a = make_agent("agent-a", "Alpha");
    let agent_b = make_agent("agent-b", "Beta");
    feed_host(cx, &shell, DomainEvent::AgentRecordUpdated(Box::new(agent_a.clone())));
    feed_host(cx, &shell, DomainEvent::AgentRecordUpdated(Box::new(agent_b.clone())));
    feed_host(
        cx,
        &shell,
        DomainEvent::AgentCatalogLoaded(ramflux_desktop_core::AgentCatalog {
            prx_version: "0.9.27".to_owned(),
            revision: "rev-cat".to_owned(),
            models: vec![ramflux_desktop_core::CatalogModel {
                provider: "anthropic".to_owned(),
                model: "claude-sonnet-4".to_owned(),
                credentials_ready: true,
            }],
            tools: Vec::new(),
            default_autonomy: "full".to_owned(),
            reserved_names: Vec::new(),
        }),
    );

    // 1) A pre-existing revision_conflict failure must NOT show before submitting settings,
    //    and a conflict on agent-a must NOT bleed onto agent-b.
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_UPDATE.to_owned(),
            code: FailureCode::Daemon("AgentRefused".to_owned()),
            message: "backend.agent.revision_conflict".to_owned(),
            context_id: None,
        }),
    );
    click(cx, handle, "agent-settings-agent-a");
    assert!(
        !exists(cx, handle, "agent-settings-conflict"),
        "stale revision_conflict before settings submit must not render"
    );

    // Submit a change on agent-a and inject a fresh revision_conflict failure.
    click(cx, handle, "agent-settings-autonomy-supervised");
    click(cx, handle, "agent-settings-save");
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_UPDATE.to_owned(),
            code: FailureCode::Daemon("AgentRefused".to_owned()),
            message: "backend.agent.revision_conflict".to_owned(),
            context_id: None,
        }),
    );
    assert!(
        exists(cx, handle, "agent-settings-conflict"),
        "fresh revision_conflict for agent-a must render on agent-a settings form"
    );

    // Switching to agent-b's settings form must NOT show agent-a's conflict banner.
    click(cx, handle, "agent-settings-agent-b");
    assert!(
        !exists(cx, handle, "agent-settings-conflict"),
        "agent-a revision_conflict must not bleed onto agent-b"
    );

    // 2) Persona edit form must stay open (preserving typed inputs) on cancel and on failure,
    //    and close only after success.
    click(cx, handle, "agent-edit-agent-a");
    assert!(exists(cx, handle, "agent-edit-name"));
    type_into(cx, handle, "agent-edit-name", "Edited");
    click(cx, handle, "agent-edit-save");
    assert!(strip_open(cx, &shell), "persona edit asks for confirmation");
    assert!(
        exists(cx, handle, "agent-edit-name"),
        "persona form must stay open while awaiting confirmation"
    );
    click(cx, handle, "confirm-cancel");
    assert!(
        exists(cx, handle, "agent-edit-name"),
        "cancelling persona confirmation must not wipe the edit form"
    );
    // Confirm, then fail: form must remain open with user input intact.
    click(cx, handle, "agent-edit-save");
    tap_confirm(cx, handle);
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_PERSONA_EDIT.to_owned(),
            code: FailureCode::Daemon("AgentRefused".to_owned()),
            message: "backend.agent.persona_invalid".to_owned(),
            context_id: None,
        }),
    );
    assert!(
        exists(cx, handle, "agent-edit-name"),
        "failed persona save must keep form open without losing user input"
    );
    // Save again and report success -> form closes cleanly.
    click(cx, handle, "agent-edit-save");
    tap_confirm(cx, handle);
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectSucceeded { method: methods::AGENT_PERSONA_EDIT.to_owned() },
    );
    assert!(
        !exists(cx, handle, "agent-edit-name"),
        "confirmed persona save success closes the form"
    );

    // 3) Access edit form also stays open on failure and closes only on success.
    click(cx, handle, "agent-access-agent-a");
    assert!(exists(cx, handle, "agent-access-save"));
    click(cx, handle, "agent-access-save");
    tap_confirm(cx, handle);
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_ACCESS_SET.to_owned(),
            code: FailureCode::Daemon("AgentRefused".to_owned()),
            message: "backend.agent.stale_base".to_owned(),
            context_id: None,
        }),
    );
    assert!(exists(cx, handle, "agent-access-save"), "failed access save must keep form open");
    click(cx, handle, "agent-access-save");
    tap_confirm(cx, handle);
    feed_host(
        cx,
        &shell,
        DomainEvent::EffectSucceeded { method: methods::AGENT_ACCESS_SET.to_owned() },
    );
    assert!(
        !exists(cx, handle, "agent-access-save"),
        "confirmed access save success closes the form"
    );
}
