// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Account, devices, backup and entry references through the production root,
//! and the lock pages of one or several accounts (lock page with and without
//! a display name, the account picker, a row's lock page, "Back to accounts",
//! "Add another account", the app lock holding one account while another is
//! session-locked, the remove dialog and its notice) and Settings › App lock
//! ("Lock now" enabled, and disabled with its reason), and the recovery
//! steps opened from a lock page (the account row on each step, the
//! fingerprint only under collapsed technical details), in English and
//! Simplified Chinese. The lock states are fed to the mock daemon as its
//! account listing and app lock reads would report them.

use gpui_kit::HeadlessAppContext;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, Entity, Point, Window, WindowBounds, WindowOptions, px, size,
};
use ramflux_desktop_core::{
    Account, AccountId, AccountKind, AppLock, AppLockState, DomainEvent, LockState, Networking,
    SecureSessions,
};
use ramflux_desktop_ui::{AppAssets, Shell, settings::SettingsSection};
use std::{error::Error, path::PathBuf, sync::Arc};

#[path = "common/lock_family.rs"]
mod lock_family_ids;
use lock_family_ids::ERROR_ELEMENTS;

fn main() -> Result<(), Box<dyn Error>> {
    let Some(out) = std::env::var_os("RAMFLUX_SHOTS_DIR").map(PathBuf::from) else {
        println!("desk settings shots: skipped; set RAMFLUX_SHOTS_DIR to the output directory");
        return Ok(());
    };
    std::fs::create_dir_all(&out)?;
    // `RAMFLUX_SHOTS_SCENES=host` writes the runtime panel scenes only.
    if std::env::var("RAMFLUX_SHOTS_SCENES").as_deref() == Ok("host") {
        return host_scenes(&out);
    }
    for width in [640., 800., 1024., 1440.] {
        for (label, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
            for (page, section) in [
                ("account", Some(SettingsSection::Account)),
                ("devices", Some(SettingsSection::Devices)),
                ("backup", Some(SettingsSection::Backup)),
                ("entry", None),
            ] {
                let mut cx = HeadlessAppContext::with_platform(
                    gpui_kit::platform::current_platform(true).text_system(),
                    Arc::new(AppAssets),
                    gpui_kit::platform::current_headless_renderer,
                );
                cx.update(|cx| {
                    gpui_kit::init(cx);
                    ramflux_desktop_ui::init(cx);
                    ramflux_desktop_ui::assets::load_fonts(cx).expect("bundled fonts");
                    Theme::change(mode, None, cx);
                    ramflux_desktop_ui::i18n::select_locale("en", cx);
                });
                let (handle, shell) = cx
                    .update(|cx| {
                        gpui_kit::open_window(
                            WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(Bounds {
                                    origin: Point::default(),
                                    size: size(px(width), px(860.)),
                                })),
                                focus: false,
                                show: false,
                                ..Default::default()
                            },
                            cx,
                            |window, cx| {
                                cx.new(|cx| {
                                    Shell::with_scenario(
                                        if section.is_some() {
                                            "s09_multi_account_day"
                                        } else {
                                            "s01_first_run"
                                        },
                                        false,
                                        window,
                                        cx,
                                    )
                                })
                            },
                        )
                    })
                    .map_err(|e| e.to_string())?;
                let store = cx.update(|cx| shell.read(cx).store().clone());
                cx.update(|cx| store.update(cx, |store, cx| store.advance(1000, cx)));
                cx.run_until_parked();
                if let Some(section) = section {
                    cx.update(|cx| {
                        shell.update(cx, |shell, cx| shell.open_settings_at(section, cx))
                    });
                }
                cx.run_until_parked();
                cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                    .map_err(|e| e.to_string())?;
                let screenshot = cx.capture_screenshot(handle).map_err(|e| e.to_string())?;
                let path = out.join(format!("desk-{page}-{width}-{label}.png"));
                screenshot.save(&path)?;
                println!("wrote {}", path.display());
            }
        }
    }
    lock_scenes(&out)?;
    host_scenes(&out)?;
    Ok(())
}

/// The window a set of lock scenes is drawn in.
#[derive(Clone, Copy)]
struct Geo {
    width: f32,
    height: f32,
    /// Appended to each capture's name.
    suffix: &'static str,
    /// Only the light theme is captured.
    light_only: bool,
}

/// The text of `en` or `zh` for `locale`.
fn word<'a>(locale: &str, en: &'a str, zh: &'a str) -> &'a str {
    if locale == "zh-CN" { zh } else { en }
}

/// One window on the multi-account scenario, for the lock scenes.
struct Scene {
    cx: HeadlessAppContext,
    handle: gpui_kit::AnyWindowHandle,
    shell: Entity<Shell>,
    geo: Geo,
}

impl Scene {
    fn open_wide(locale: &str, width: f32, height: f32) -> Result<Self, Box<dyn Error>> {
        Self::open(locale, Geo { width, height, suffix: "", light_only: false })
    }

    fn open(locale: &str, geo: Geo) -> Result<Self, Box<dyn Error>> {
        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(AppAssets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            ramflux_desktop_ui::init(cx);
            // The bundled faces, as the app registers them at start-up.
            ramflux_desktop_ui::assets::load_fonts(cx).expect("bundled fonts");
            ramflux_desktop_ui::i18n::select_locale(locale, cx);
        });
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(geo.width), px(geo.height)),
                        })),
                        focus: false,
                        show: false,
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            Shell::with_scenario("s09_multi_account_day", false, window, cx)
                        })
                    },
                )
            })
            .map_err(|e| e.to_string())?;
        let mut scene = Self { cx, handle, shell, geo };
        scene.advance(1000);
        Ok(scene)
    }

    /// A window with no open account: the scenario's own account (a short,
    /// made-up id) is removed, so the accounts a scene lists carry ids in
    /// the shape of real ones.
    fn open_closed_only(locale: &str, geo: Geo) -> Result<Self, Box<dyn Error>> {
        let mut scene = Self::open(locale, geo)?;
        scene
            .inject(vec![DomainEvent::AccountRemoved { account_id: AccountId::new("a-personal") }]);
        Ok(scene)
    }

    fn advance(&mut self, ms: u64) {
        let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
        self.cx.update(|cx| store.update(cx, |store, cx| store.advance(ms, cx)));
        self.cx.run_until_parked();
    }

    /// Feeds the mock daemon events as its listing and app lock reads would.
    fn inject(&mut self, events: Vec<DomainEvent>) {
        let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
        self.cx.update(|cx| {
            store.update(cx, |h, _| {
                let mock = h.mock_mut().expect("a mock source");
                for event in events {
                    mock.inject(0, event);
                }
            })
        });
        self.advance(100);
    }

    /// Lets the mock daemon recover `id` from the demo phrase and `code`.
    fn allow_recovery(&mut self, id: &str, label: &str, code: &str) {
        let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
        self.cx.update(|cx| {
            store.update(cx, |h, _| {
                let mock = h.mock_mut().expect("a mock source");
                mock.ceremony_mut().recovery_mut().allow(id, label, code);
            })
        });
    }

    /// Types the recovery phrase and the account code into the recovery form.
    fn fill_recovery(&mut self, phrase: String, code: &str) {
        let shell = self.shell.clone();
        let panel = self.cx.update(|cx| shell.read(cx).entry().read(cx).recovery().clone());
        let code = code.to_owned();
        self.window(move |window, cx| {
            let [phrase_input, code_input] = panel.read(cx).inputs().map(Clone::clone);
            phrase_input.update(cx, |input, cx| input.set_value(phrase, window, cx));
            code_input.update(cx, |input, cx| input.set_value(code, window, cx));
        });
    }

    fn window<R>(&mut self, f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R) -> R {
        let result = self
            .cx
            .update_window(self.handle, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .expect("window");
        self.cx.run_until_parked();
        result
    }

    /// Clicks `id`; a target that is not on screen fails the program.
    fn click(&mut self, id: &str) {
        assert!(self.has(id), "click target {id} is not on screen");
        let id = id.to_owned();
        self.window(move |window, cx| window.click(id, cx));
    }

    fn page(&mut self) -> ramflux_desktop_ui::route::Page {
        let shell = self.shell.clone();
        self.cx.update(|cx| shell.read(cx).page())
    }

    /// The lock page's title (the bound account's name), when it shows one.
    fn lock_title(&mut self) -> Option<String> {
        self.window(|window, _| {
            window.try_find("lock-title").and_then(|e| e.label().map(str::to_owned))
        })
    }

    /// The owner restarts a runtime that hangs: the restart is never
    /// answered, the panel's wait runs out, and the status read it sends is
    /// refused as well.
    fn restart_unanswered(&mut self) {
        use ramflux_desktop_core::{AgentHostState, AgentRefusal};
        let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
        self.cx.update(|cx| {
            store.update(cx, |h, _| {
                let agents = h.mock_mut().expect("a mock source").ceremony_mut().agents_mut();
                agents.script_host_state(AgentHostState::Running);
                agents.script_restart_unanswered(true);
                agents.script_status_refusal(Some(AgentRefusal::PrxUnavailable));
            })
        });
        self.click("agent-runtime-restart");
        assert!(self.has("agent-runtime-status-check"), "starting offers the status read");
        let wait = ramflux_desktop_ui::settings::agents::RESTART_WAIT;
        self.cx.advance_clock(wait + std::time::Duration::from_secs(1));
        self.cx.run_until_parked();
        self.advance(1000);
    }

    fn has(&mut self, id: &str) -> bool {
        let id = id.to_owned();
        self.window(move |window, _| window.try_find(id).is_some())
    }

    /// The text a node is announced with.
    fn text_of(&mut self, id: &str) -> Option<String> {
        let id = id.to_owned();
        self.window(move |window, _| window.try_find(id).and_then(|e| e.label().map(str::to_owned)))
    }

    /// A page that is not in an error state shows none of the lock family's
    /// error elements, nor the generic failure sentence. The failure names
    /// the page, the element and its text.
    fn assert_no_error(&mut self, page: &str) {
        for id in ERROR_ELEMENTS {
            if self.has(id) {
                let text = self.text_of(id);
                panic!(
                    "{page}: the error element {id} ({text:?}) is on a page that is not in an error state"
                );
            }
        }
        let generic = ramflux_desktop_ui::i18n::tr("backend.failure.generic").to_string();
        let found = self.window(move |window, _| !window.find_all_by_label(&generic).is_empty());
        assert!(
            !found,
            "{page}: the generic failure sentence is on a page that is not in an error state"
        );
    }

    /// A capture of a page that is not in an error state.
    fn shot(&mut self, out: &std::path::Path, name: &str, locale: &str) -> Result<(), String> {
        self.assert_no_error(name);
        self.capture(out, name, locale)
    }

    /// A capture of a page whose expected state is an error: `id` is the one
    /// element of the error list that shows (or, with `exact` false, the
    /// text starts with `text`: a countdown follows it), and says `text`.
    fn shot_error(
        &mut self,
        out: &std::path::Path,
        name: &str,
        locale: &str,
        (id, text, exact): (&str, &str, bool),
    ) -> Result<(), String> {
        let shown = self.text_of(id).unwrap_or_else(|| panic!("{name}: {id} is not on screen"));
        let ok = if exact { shown == text } else { shown.starts_with(text) };
        assert!(ok, "{name}: {id} says {shown:?}, expected {text:?}");
        for other in ERROR_ELEMENTS {
            assert!(
                other == id || !self.has(other),
                "{name}: {other} is on screen beside the expected {id}"
            );
        }
        self.capture(out, name, locale)
    }

    fn capture(&mut self, out: &std::path::Path, name: &str, locale: &str) -> Result<(), String> {
        let modes: &[(ThemeMode, &str)] = if self.geo.light_only {
            &[(ThemeMode::Light, "light")]
        } else {
            &[(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")]
        };
        for (mode, label) in modes {
            self.cx.update(|cx| {
                Theme::change(*mode, None, cx);
                cx.refresh_windows();
            });
            self.window(|_, _| {});
            let image = self.cx.capture_screenshot(self.handle).map_err(|e| e.to_string())?;
            let path = out.join(format!("{name}{}_{locale}_{label}.png", self.geo.suffix));
            image.save(&path).map_err(|e| e.to_string())?;
            println!("wrote {}", path.display());
        }
        self.cx.update(|cx| Theme::change(ThemeMode::Light, None, cx));
        Ok(())
    }
}

fn person(id: &str, label: &str, lock_state: LockState) -> DomainEvent {
    DomainEvent::AccountUpdated(Account {
        id: AccountId::new(id),
        label: label.to_owned(),
        kind: AccountKind::HumanInteractive,
        account_anchor: None,
        custodian_account_id: None,
        node_id: None,
        device_id: None,
        lock_state,
        self_participant_id: None,
        secure_sessions: SecureSessions::Ready,
        networking_session: None,
        networking_custody: None,
        authority_blocked: false,
        networking_failure: None,
        networking_reason: None,
        networking: Networking::Live,
    })
}

fn app_lock(id: &str, enabled: bool, state: AppLockState, exhausted: bool) -> DomainEvent {
    DomainEvent::AppLockChanged {
        account_id: AccountId::new(id),
        lock: AppLock {
            enabled,
            timeout_ms: 300_000,
            state,
            code_attempts_exhausted: exhausted,
            ..AppLock::default()
        },
    }
}

/// An app lock as core reports it, with its reason (`cold_start` for an
/// account never opened since the daemon started) and a running wait.
fn app_lock_reason(
    id: &str,
    state: AppLockState,
    reason: &str,
    wait_ms: Option<u64>,
) -> DomainEvent {
    DomainEvent::AppLockChanged {
        account_id: AccountId::new(id),
        lock: AppLock {
            enabled: true,
            timeout_ms: 300_000,
            state,
            reason: Some(reason.to_owned()),
            engaged: Some(reason != "cold_start"),
            code_retry_after_ms: wait_ms,
            generation: 7,
            ..AppLock::default()
        },
    }
}

/// The account code the mock daemon checks on a recovery.
const RECOVERY_CODE: &str = "482915";

/// What a runtime scene does after its events are fed.
#[derive(Clone, Copy)]
enum Act<'a> {
    /// Nothing: the fed state is shown.
    Show,
    /// Clicks a button.
    Click(&'a str),
    /// The owner restarts, the runtime never answers, and the status read
    /// sent after the wait is refused too.
    RestartUnanswered,
}

/// Settings › Agents, the PRX runtime panel as the owner meets it: each host
/// state, no runtime installed, an unreachable runtime with its refusal, a
/// restart unanswered past its wait, the Stop and Uninstall confirmations, a
/// roster with an agent (its avatar and AI marker), and a narrow window.
/// Each is named `host-<state>_<locale>_<theme>.png`.
fn host_scenes(out: &std::path::Path) -> Result<(), Box<dyn Error>> {
    use ramflux_desktop_core::{
        AgentAccess, AgentHostState, AgentHostStatus, AgentLifecycle, AgentPersona, AgentRecord,
        AgentRefusal,
    };
    let status = |state: AgentHostState, refusal: Option<AgentRefusal>, nonce: u64| {
        DomainEvent::AgentHostUpdated(AgentHostStatus {
            state,
            prx_version: (state != AgentHostState::Absent).then(|| "0.4.2".to_owned()),
            refusal,
            state_dir: None,
            applied: false,
            nonce,
            changes_runtime: false,
        })
    };
    let roster = || DomainEvent::AgentsListed {
        records: vec![AgentRecord {
            agent_anchor: "agent-research".into(),
            custodian_anchor: "owner".into(),
            persona: AgentPersona {
                name: "Research helper".into(),
                avatar: "preset:spark:teal".into(),
                responsibility: "Reads papers".into(),
            },
            lifecycle: AgentLifecycle::Active,
            access: AgentAccess::owner_only(),
            role: "named".into(),
            base: serde_json::json!({"id": "base-1"}),
            runtime_name: "a_agent-research".into(),
            settings: None,
            voice_call_capable: false,
        }],
        journal_cursor: "cursor-1".into(),
    };
    // (name, width, events fed first, what the owner does, ids that must be on screen)
    type Case<'a> = (&'a str, f32, Vec<DomainEvent>, Act<'a>, &'a [&'a str]);
    let cases: Vec<Case> = vec![
        ("running", 1024., vec![status(AgentHostState::Running, None, 0)], Act::Show, &[]),
        ("stopped", 1024., vec![status(AgentHostState::Stopped, None, 0)], Act::Show, &[]),
        (
            "absent",
            1024.,
            vec![status(AgentHostState::Absent, None, 0)],
            Act::Show,
            &["agent-runtime-install", "agent-create-runtime-first"],
        ),
        (
            "starting",
            1024.,
            vec![status(AgentHostState::Starting, None, 0)],
            Act::Show,
            &["agent-runtime-status-check"],
        ),
        (
            "restart-timeout",
            1024.,
            vec![status(AgentHostState::Running, None, 0)],
            Act::RestartUnanswered,
            &["agent-runtime-unreachable", "agent-runtime-restart"],
        ),
        (
            "unreachable",
            1024.,
            vec![
                status(AgentHostState::Running, None, 0),
                status(AgentHostState::Running, Some(AgentRefusal::PrxUnavailable), 1),
            ],
            Act::Show,
            &["agent-runtime-unreachable"],
        ),
        (
            "unreachable-spawn",
            1024.,
            vec![
                status(AgentHostState::Running, None, 0),
                status(AgentHostState::Running, Some(AgentRefusal::PrxSpawn), 1),
            ],
            Act::Show,
            &["agent-runtime-unreachable"],
        ),
        (
            "confirm-uninstall",
            1024.,
            vec![status(AgentHostState::Running, None, 0)],
            Act::Click("agent-runtime-uninstall"),
            &["confirm-accept"],
        ),
        (
            "confirm-stop",
            1024.,
            vec![status(AgentHostState::Running, None, 0)],
            Act::Click("agent-runtime-stop"),
            &["confirm-accept"],
        ),
        (
            "roster",
            1024.,
            vec![status(AgentHostState::Running, None, 0), roster()],
            Act::Show,
            &[
                "agent-row-agent-research",
                "agent-avatar-agent-research",
                "agent-ai-marker-agent-research",
            ],
        ),
        (
            "narrow",
            900.,
            vec![
                status(AgentHostState::Running, None, 0),
                status(AgentHostState::Running, Some(AgentRefusal::PrxUnavailable), 1),
            ],
            Act::Show,
            &["agent-runtime-unreachable"],
        ),
    ];
    for locale in ["en", "zh-CN"] {
        for (name, width, events, act, shown) in &cases {
            let mut s = Scene::open_wide(locale, *width, 860.)?;
            s.inject(events.clone());
            let shell = s.shell.clone();
            s.cx.update(|cx| {
                shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Agents, cx))
            });
            s.advance(100);
            assert!(
                s.has("agent-runtime-status") || s.has("agent-runtime-unreachable"),
                "{name}: the status line"
            );
            match *act {
                Act::Show => {}
                Act::Click(id) => s.click(id),
                Act::RestartUnanswered => s.restart_unanswered(),
            }
            for id in *shown {
                assert!(s.has(id), "{name}: {id} is on screen");
            }
            s.shot(out, &format!("host-{name}"), locale)?;
        }
    }
    Ok(())
}

/// A closed account id in the shape of a real one (`account-` and 43
/// base64url characters), so its short id renders as `xxxx xxxx`.
const PERSONAL: &str = "account-pV3kQ9xT2mLw8RzN1cYhB6uJ4sEaD7fGoKi0XtWyZnM";
/// Another, sorting before [`PERSONAL`].
const ARCHIVE: &str = "account-0aR5nHq8Lz2WvY7bTc9XeMd3UjK1oPfGiS4tNxVwBlE";

/// The lock pages and Settings › App lock, each named
/// `lock-NN_<state>_<locale>_<theme>.png`: English and Simplified Chinese at
/// the default size in both themes, and English at the minimum window size
/// in the light theme.
fn lock_scenes(out: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let default = Geo { width: 1024., height: 860., suffix: "", light_only: false };
    let (min_width, min_height) = ramflux_desktop_ui::MIN_WINDOW_SIZE;
    let minimum = Geo { width: min_width, height: min_height, suffix: "_min", light_only: true };
    for (locale, geo) in [("en", default), ("zh-CN", default), ("en", minimum)] {
        lock_family(out, locale, geo)?;
    }
    Ok(())
}

/// A single closed account with the recovery capability on and the mock
/// daemon ready to recover it: the lock page with its early "Recover".
fn single_account(locale: &str, geo: Geo) -> Result<Scene, Box<dyn Error>> {
    let mut s = Scene::open_closed_only(locale, geo)?;
    s.inject(vec![
        DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
            born_v3_creation: true,
            ..ramflux_desktop_core::Capabilities::default()
        }),
        person(PERSONAL, "Personal", LockState::Locked),
    ]);
    s.allow_recovery(PERSONAL, "Personal", RECOVERY_CODE);
    Ok(s)
}

/// The daemon ends the recovery on its account code (the answer the lock
/// page shows).
fn recovery_code_answer(failure: ramflux_desktop_core::CeremonyFailure) -> DomainEvent {
    DomainEvent::RecoveryUpdated(ramflux_desktop_core::RecoveryCeremony {
        phase: ramflux_desktop_core::RecoveryPhase::Failed(failure),
        account_id: AccountId::new(PERSONAL),
        anchor: String::new(),
        ceremony_id: "recovery-mock-1".to_owned(),
        expires_at: ramflux_desktop_core::Timestamp(0),
    })
}

fn lock_family(out: &std::path::Path, locale: &str, geo: Geo) -> Result<(), Box<dyn Error>> {
    let (personal, archive) = (PERSONAL, ARCHIVE);
    // The scenario's own account (its id is a made-up short one): the
    // presented account of the cover scenes.
    let presented = "a-personal";
    let minimum = geo.suffix == "_min";
    {
        // 00. Settings › Devices: the devices by their names and platform,
        // and the name field Rename opens.
        let mut s = Scene::open(locale, geo)?;
        let shell = s.shell.clone();
        s.cx.update(|cx| {
            shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Devices, cx))
        });
        s.advance(100);
        s.shot(out, "devices-01_labels", locale)?;
        s.click("device-rename-dev-phone-01");
        assert!(s.has("device-rename-input"));
        s.shot(out, "devices-02_rename", locale)?;

        // 01. The app lock holds "Personal": its lock page names it.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![app_lock(presented, true, AppLockState::Locked, false)]);
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(s.has("lock-short-id"), "the short id line (decision 13)");
        s.shot(out, "lock-01_named", locale)?;
        // 01b. Wrong code: one status line under the field.
        s.inject(vec![DomainEvent::AppLockCodeRefused {
            account_id: AccountId::new(presented),
            refusal: ramflux_desktop_core::AppLockCodeRefusal::Wrong,
        }]);
        assert!(s.has("lock-wrong-code"));
        s.shot_error(
            out,
            "lock-01b_wrong_code",
            locale,
            (
                "lock-wrong-code",
                word(
                    locale,
                    "That account code is not right.",
                    "\u{8d26}\u{6237}\u{7801}\u{4e0d}\u{6b63}\u{786e}\u{3002}",
                ),
                true,
            ),
        )?;
        // 01b2. The lock read again after the wrong code: the attempts left
        // before exhaustion on the same line.
        s.inject(vec![DomainEvent::AppLockChanged {
            account_id: AccountId::new(presented),
            lock: AppLock {
                enabled: true,
                timeout_ms: 300_000,
                state: AppLockState::Locked,
                code_attempts_left: Some(7),
                ..AppLock::default()
            },
        }]);
        s.shot_error(
            out,
            "lock-01b2_wrong_code_attempts_left",
            locale,
            (
                "lock-wrong-code",
                word(
                    locale,
                    "That account code is not right. 7 attempts left.",
                    "\u{8d26}\u{6237}\u{7801}\u{4e0d}\u{6b63}\u{786e}\u{3002}\u{8fd8}\u{53ef}\u{5c1d}\u{8bd5} 7 \u{6b21}\u{3002}",
                ),
                true,
            ),
        )?;
        // 01c. A wait after wrong codes: the field and Unlock disabled.
        s.inject(vec![app_lock_reason(presented, AppLockState::Locked, "timeout", Some(300_000))]);
        assert!(s.has("lock-code-wait"));
        s.shot_error(
            out,
            "lock-01c_wait",
            locale,
            (
                "lock-code-wait",
                word(
                    locale,
                    "Too many tries. Try again in ",
                    "\u{5c1d}\u{8bd5}\u{6b21}\u{6570}\u{8fc7}\u{591a}\u{3002}\u{8bf7}\u{5728} ",
                ),
                false,
            ),
        )?;

        // 02. An account whose label is its own id: "Account", never the id.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![
            person(presented, presented, LockState::Unlocked),
            app_lock(presented, true, AppLockState::Locked, false),
        ]);
        let title = s.lock_title().unwrap_or_default();
        assert_eq!(
            title,
            word(locale, "Account", "\u{8d26}\u{6237}"),
            "the fallback name, never the id"
        );
        s.shot(out, "lock-02_no_display_name", locale)?;

        // 03-06. Two session-locked accounts: the picker, a row's lock page,
        // "Back to accounts", "Add another account".
        let mut s = Scene::open_closed_only(locale, geo)?;
        s.inject(vec![
            person(archive, "Archive", LockState::Locked),
            person(personal, "Personal", LockState::Locked),
        ]);
        assert!(s.has("account-picker"));
        s.shot(out, "lock-03_picker", locale)?;
        s.click(&format!("account-{personal}"));
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(s.has("lock-back"));
        s.shot(out, "lock-04_picker_row_lock_page", locale)?;
        s.click("lock-back");
        assert!(s.has("account-picker"));
        s.shot(out, "lock-05_back_to_accounts", locale)?;
        s.click("account-add");
        assert!(s.has("account-add-back") && s.has("account-add-choice"));
        assert!(!s.has("entry-steps"), "no stepper next to existing accounts");
        s.shot(out, "lock-06_add_another_account", locale)?;
        s.click("entry-add-restore");
        assert!(s.has("entry-full-restore"));
        s.shot(out, "lock-06b_add_restore_from_backup", locale)?;

        // 03b. Two accounts the daemon reported no name for: both rows read
        // "Account" with the person glyph, told apart by their short ids.
        let mut s = Scene::open_closed_only(locale, geo)?;
        s.inject(vec![
            person(archive, archive, LockState::Locked),
            person(personal, personal, LockState::Locked),
        ]);
        assert!(s.has("account-picker"));
        s.shot(out, "lock-03b_picker_unnamed", locale)?;

        // 07. R2-M2: the app lock holds "Personal" while "Archive" is
        // session-locked and sorts first: Personal's page, no picker.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![
            person(archive, "Archive", LockState::Locked),
            app_lock(presented, true, AppLockState::Locked, false),
        ]);
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(!s.has("account-picker") && !s.has("lock-back"));
        s.shot(out, "lock-07_app_lock_bound_beside_session_lock", locale)?;

        // 08-09. Code attempts used up: the exhausted page, the remove
        // dialog, then the notice.
        s.inject(vec![app_lock(presented, true, AppLockState::Locked, true)]);
        assert!(s.has("lock-code-exhausted") && s.has("lock-short-id"));
        s.shot_error(
            out,
            "lock-08a_exhausted",
            locale,
            (
                "lock-code-exhausted",
                word(
                    locale,
                    "This account is locked on this device. Recover it with its recovery phrase and account code, or remove it from this device.",
                    "\u{6b64}\u{8d26}\u{6237}\u{5df2}\u{5728}\u{672c}\u{8bbe}\u{5907}\u{4e0a}\u{9501}\u{5b9a}\u{3002}\u{8bf7}\u{7528}\u{6062}\u{590d}\u{77ed}\u{8bed}\u{548c}\u{8d26}\u{6237}\u{7801}\u{6062}\u{590d}\u{ff0c}\u{6216}\u{5c06}\u{5176}\u{4ece}\u{672c}\u{8bbe}\u{5907}\u{79fb}\u{9664}\u{3002}",
                ),
                true,
            ),
        )?;
        s.click("lock-remove");
        assert!(s.has("lock-remove-confirm"), "the remove dialog");
        s.shot(out, "lock-08_remove_dialog", locale)?;
        s.click("lock-remove-ack");
        s.shot(out, "lock-08b_remove_dialog_acknowledged", locale)?;
        s.click("lock-remove-confirm");
        s.inject(vec![DomainEvent::AccountRemoved { account_id: AccountId::new(presented) }]);
        // The notice line carries no test id of its own: the image shows it.
        assert_eq!(s.lock_title().as_deref(), Some("Archive"), "the remaining account");
        s.shot(out, "lock-09_removed_notice", locale)?;

        // 12. Row 1 over another open account: the presented account is
        // held, the other is open; the cover stays bound to the presented one.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![
            person(archive, "Archive", LockState::Unlocked),
            app_lock(presented, true, AppLockState::Locked, false),
        ]);
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(!s.has("account-picker") && !s.has("lock-back") && !s.has("lock-add"));
        s.shot(out, "lock-12_cover_over_open_account", locale)?;

        // 12b. The same cover with the recovery capability on: "Recover
        // with recovery phrase" is offered before the attempts run out.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![
            DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
                born_v3_creation: true,
                ..ramflux_desktop_core::Capabilities::default()
            }),
            person(archive, "Archive", LockState::Unlocked),
            app_lock(presented, true, AppLockState::Locked, false),
        ]);
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(s.has(&format!("account-recover-{presented}")), "the early Recover");
        assert!(!s.has("account-picker") && !s.has("lock-back") && !s.has("lock-add"));
        s.shot(out, "lock-12b_cover_recover_early", locale)?;

        // 13-14. Row 3 with R3-M1: the presented account is open, another
        // is merely closed (cold start, app lock on): the workspace, and the
        // switcher lists it as locked with its own lock page.
        let mut s = Scene::open(locale, geo)?;
        s.inject(vec![
            person(archive, "Archive", LockState::Locked),
            app_lock_reason(archive, AppLockState::Locked, "cold_start", None),
        ]);
        assert_eq!(s.page(), ramflux_desktop_ui::route::Page::Workspace, "R3-M1: no cover");
        s.click("nav-account");
        assert!(s.has("identity-menu") && s.has("identity-add-account"));
        // Round 5: open and locked rows carry their short id lines.
        assert!(s.has(&format!("identity-short-{archive}")), "the locked row's short id");
        assert!(s.has(&format!("identity-short-{presented}")), "the open row's short id");
        s.shot(out, "lock-13_switcher_locked_row", locale)?;
        s.click(&format!("identity-unlock-{archive}"));
        assert_eq!(s.lock_title().as_deref(), Some("Archive"));
        assert!(s.has("lock-back"), "the way back to the workspace");
        s.shot(out, "lock-14_lock_page_from_switcher", locale)?;
        s.click("lock-back");
        assert_eq!(s.page(), ramflux_desktop_ui::route::Page::Workspace);
        // Another account held by an engaged app lock, not presented: the
        // presented account stays usable (same screen as 13).
        s.inject(vec![app_lock_reason(archive, AppLockState::Locked, "manual", None)]);
        assert_eq!(s.page(), ramflux_desktop_ui::route::Page::Workspace, "no cover for B");
        // "Add another account" from the switcher.
        s.click("nav-account");
        s.click("identity-add-account");
        assert!(s.has("account-add-choice"));
        s.shot(out, "lock-15_add_from_switcher", locale)?;

        // 16. Row 7: one closed account: its lock page, with "Add another
        // account" and the recover button.
        let mut s = Scene::open_closed_only(locale, geo)?;
        s.inject(vec![
            DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
                born_v3_creation: true,
                ..ramflux_desktop_core::Capabilities::default()
            }),
            person(personal, "Personal", LockState::Locked),
        ]);
        assert_eq!(s.lock_title().as_deref(), Some("Personal"));
        assert!(s.has("lock-add") && !s.has("account-picker"));
        s.shot(out, "lock-16_single_account", locale)?;
        // 17. The recover screen opened from it (button order).
        s.allow_recovery(personal, "Personal", RECOVERY_CODE);
        s.click(&format!("account-recover-{personal}"));
        assert!(s.has("recovery-account"), "the account row (decision 18)");
        s.shot(out, "lock-17_recover_start", locale)?;
        // 17b-17f. The recovery steps (decision 18): the account row on
        // each, nothing to type or compare about the fingerprint, which is
        // only under the collapsed technical details.
        s.click("recovery-continue");
        s.advance(300);
        assert!(s.has("recovery-check") && s.has("recovery-account"));
        assert!(!s.has("recovery-fingerprint-input") && !s.has("recovery-anchor"));
        s.shot(out, "lock-17b_recover_form", locale)?;
        s.click("recovery-details-toggle");
        assert!(s.has("recovery-anchor"), "the fingerprint under the details");
        s.shot(out, "lock-17c_recover_technical_details", locale)?;
        s.click("recovery-details-toggle");
        s.fill_recovery(ramflux_desktop_test::mock_recovery::demo_phrase(), RECOVERY_CODE);
        s.shot(out, "lock-17d_recover_ready", locale)?;
        s.click("recovery-submit");
        assert!(s.has("recovery-checking") && s.has("recovery-account"));
        s.shot(out, "lock-17e_recover_checking", locale)?;
        s.advance(300);
        assert!(s.has("recovery-done") && s.has("recovery-account"));
        s.shot(out, "lock-17f_recover_done", locale)?;
        // 17g. A recovery cancelled on the form: the end names the account.
        let mut s = Scene::open_closed_only(locale, geo)?;
        s.inject(vec![
            DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
                born_v3_creation: true,
                ..ramflux_desktop_core::Capabilities::default()
            }),
            person(personal, "Personal", LockState::Locked),
        ]);
        s.allow_recovery(personal, "Personal", RECOVERY_CODE);
        s.click(&format!("account-recover-{personal}"));
        s.click("recovery-continue");
        s.advance(300);
        s.click("recovery-cancel");
        s.advance(300);
        assert!(s.has("recovery-ended") && s.has("recovery-account"));
        s.shot_error(
            out,
            "lock-17g_recover_cancelled",
            locale,
            (
                "recovery-ended-text",
                word(
                    locale,
                    "Recovery cancelled. Nothing was changed.",
                    "\u{6062}\u{590d}\u{5df2}\u{53d6}\u{6d88}\u{3002}\u{672a}\u{505a}\u{4efb}\u{4f55}\u{66f4}\u{6539}\u{3002}",
                ),
                true,
            ),
        )?;

        // 17h. The recovery phrase does not match the account: the one
        // attempt ends, and the page says so with the account row above.
        let mut s = single_account(locale, geo)?;
        s.click(&format!("account-recover-{personal}"));
        s.click("recovery-continue");
        s.advance(300);
        let mut words: Vec<String> = ramflux_desktop_test::mock_recovery::demo_phrase()
            .split(' ')
            .map(str::to_owned)
            .collect();
        words.swap(0, 1);
        s.fill_recovery(words.join(" "), RECOVERY_CODE);
        s.click("recovery-submit");
        s.advance(300);
        assert!(s.has("recovery-ended") && s.has("recovery-account"));
        s.shot_error(
            out,
            "lock-17h_recover_mismatch",
            locale,
            (
                "recovery-ended-text",
                word(
                    locale,
                    "The recovery phrase does not match this account.",
                    "\u{6062}\u{590d}\u{77ed}\u{8bed}\u{4e0e}\u{6b64}\u{8d26}\u{6237}\u{4e0d}\u{5339}\u{914d}\u{3002}",
                ),
                true,
            ),
        )?;

        // 17i. The phrase was accepted and the account code must wait.
        let mut s = single_account(locale, geo)?;
        s.click(&format!("account-recover-{personal}"));
        s.click("recovery-continue");
        s.advance(300);
        s.inject(vec![
            recovery_code_answer(ramflux_desktop_core::CeremonyFailure::CodeWait),
            app_lock_reason(personal, AppLockState::Locked, "timeout", Some(300_000)),
        ]);
        s.shot_error(
            out,
            "lock-17i_recover_phrase_accepted",
            locale,
            (
                "lock-phrase-accepted",
                word(
                    locale,
                    "Recovery phrase accepted. You can enter your account code in ",
                    "\u{6062}\u{590d}\u{77ed}\u{8bed}\u{5df2}\u{786e}\u{8ba4}\u{3002}\u{8bf7}\u{5728} ",
                ),
                false,
            ),
        )?;

        // 17j. The phrase was accepted and the account code was wrong, with
        // tries left: one line above Unlock.
        let mut s = single_account(locale, geo)?;
        s.click(&format!("account-recover-{personal}"));
        s.click("recovery-continue");
        s.advance(300);
        s.inject(vec![
            recovery_code_answer(ramflux_desktop_core::CeremonyFailure::WrongCode),
            app_lock(personal, true, AppLockState::Locked, false),
        ]);
        s.shot_error(
            out,
            "lock-17j_recover_wrong_code",
            locale,
            (
                "lock-recovery-wrong-code",
                word(
                    locale,
                    "That account code is not right.",
                    "\u{8d26}\u{6237}\u{7801}\u{4e0d}\u{6b63}\u{786e}\u{3002}",
                ),
                true,
            ),
        )?;

        // 17k. The same on the exhausted page: the line sits directly above
        // "Recover with recovery phrase".
        let mut s = single_account(locale, geo)?;
        s.click(&format!("account-recover-{personal}"));
        s.click("recovery-continue");
        s.advance(300);
        s.inject(vec![
            recovery_code_answer(ramflux_desktop_core::CeremonyFailure::WrongCode),
            app_lock(personal, true, AppLockState::Locked, true),
        ]);
        assert!(s.has("lock-code-exhausted"));
        s.shot_error(
            out,
            "lock-17k_exhausted_recover_wrong_code",
            locale,
            (
                "lock-recovery-wrong-code",
                word(
                    locale,
                    "That account code is not right.",
                    "\u{8d26}\u{6237}\u{7801}\u{4e0d}\u{6b63}\u{786e}\u{3002}",
                ),
                true,
            ),
        )?;

        // 18. "Add another account" with no usable node listed, before and
        // after "Create account" is pressed (G3-4).
        let mut s = Scene::open_closed_only(locale, geo)?;
        s.inject(vec![
            person(archive, "Archive", LockState::Locked),
            person(personal, "Personal", LockState::Locked),
        ]);
        let store = s.cx.update(|cx| s.shell.read(cx).store().clone());
        let nodes: Vec<ramflux_desktop_core::NodeId> = s.cx.update(|cx| {
            store.read(cx).entry_store().nodes().map(|node| node.id.clone()).collect()
        });
        s.inject(
            nodes
                .into_iter()
                .map(|node_id| DomainEvent::NodeSettingsChanged {
                    node_id,
                    enabled: Some(false),
                    is_default: None,
                })
                .collect(),
        );
        s.click("account-add");
        assert!(s.has("account-add-choice") && s.has("account-add-no-node"));
        s.shot(out, "lock-18_add_no_node", locale)?;
        s.click("account-create-phrase");
        s.shot(out, "lock-18b_add_no_node_create_pressed", locale)?;

        // 10-11. Settings › App lock: "Lock now" with the lock on, and
        // disabled with its reason with the lock off.
        for (name, enabled) in
            [("lock-10_settings_lock_now_on", true), ("lock-11_settings_lock_now_off", false)]
        {
            if minimum {
                break;
            }
            let mut s = Scene::open(locale, Geo { height: 1800., ..geo })?;
            s.inject(vec![app_lock(presented, enabled, AppLockState::Unlocked, false)]);
            let shell = s.shell.clone();
            s.cx.update(|cx| {
                shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Account, cx))
            });
            s.cx.run_until_parked();
            assert!(s.has("app-lock-now"));
            s.shot(out, name, locale)?;
        }
    }
    Ok(())
}
