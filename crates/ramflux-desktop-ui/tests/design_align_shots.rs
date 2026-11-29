// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Offscreen screenshots of the production shell at the design reference
//! size (1440×900), one per reviewed design board, in Simplified Chinese
//! and English, light and dark, with the developer panel closed. UX-FIX-01
//! round 3 adds an agent's chat row and cards (the "AI" chip and the
//! "· Agent" sender line) and the confirmation of an agent's tool request;
//! round 4 adds the agents roster while it loads and once loaded, two
//! contacts with look-alike names told apart by their short id lines, and
//! a contact row's "…" menu; round 5 adds the confirmation of a tool
//! request without a preview (the tool named in the sentence), the tool line
//! under a quoted preview, and the Contacts column's group invitation and
//! blocked sections.
//!
//! Not part of `cargo test`; run explicitly:
//!
//! ```sh
//! RAMFLUX_SHOTS_DIR=/some/dir cargo test -p ramflux-desktop-ui --test design_align_shots
//! ```

fn main() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    shots::run();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    println!("design align shots: skipped; GPUI has no headless renderer on this platform");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shots {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gpui_kit::base::Root;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Entity, HeadlessAppContext, Point, Window, WindowBounds,
        WindowHandle, WindowOptions, px, size,
    };
    use ramflux_desktop_core::{
        AgentAccess, AgentApproval, AgentLifecycle, AgentPersona, AgentRecord, ContactRequest,
        ContextId, DomainEvent, ParticipantId, RequestDirection, RequestState,
    };
    use ramflux_desktop_test::load_fixture;
    use ramflux_desktop_ui::AppAssets as Assets;
    use ramflux_desktop_ui::Shell;
    use ramflux_desktop_ui::actions::{ClosePalette, OpenPalette};
    use ramflux_desktop_ui::settings::SettingsSection;
    use ramflux_desktop_ui::workspace::WorkspaceRoute;

    /// What a shot does after each language and theme switch.
    type Prepare = dyn Fn(&mut Window, &mut gpui_kit::App);

    struct Run {
        cx: HeadlessAppContext,
        handle: WindowHandle<Root>,
        shell: Entity<Shell>,
        out: PathBuf,
    }

    impl Run {
        fn open(scenario: &str, out: &Path) -> Self {
            let name = scenario.to_owned();
            Self::open_with(out, move |window, cx| Shell::with_scenario(&name, false, window, cx))
        }

        /// The first-run shell over a local service that is not running
        /// (no socket yet) with a service program set: the start offer.
        fn open_entry(out: &Path) -> Self {
            use ramflux_desktop_ui::launch::LaunchOptions;
            use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
            // A short socket path, as the board shows one.
            let dir = PathBuf::from("/tmp").join(format!("rf-shots-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("dir");
            let program = std::env::current_exe().expect("a program path");
            Self::open_with(out, move |window, cx| {
                let options = ShellOptions {
                    source: SourceChoice::Rfd(ramflux_desktop_sdk::SdkConfig::new(
                        dir.join("rfd.sock"),
                    )),
                    launch: LaunchOptions {
                        store: ramflux_desktop_sdk::local::LaunchStore::at(
                            dir.join("desktop-settings.json"),
                        ),
                        bundled: Some(program),
                        log_dir: Some(dir.join("logs")),
                        owned: ramflux_desktop_sdk::local::OwnedDaemonFile::at(
                            dir.join("owned-daemon.json"),
                        ),
                        ..LaunchOptions::in_memory()
                    },
                    ..ShellOptions::for_scenario("", true)
                };
                Shell::with_options(options, window, cx)
            })
        }

        fn open_with(
            out: &Path,
            make: impl FnOnce(&mut Window, &mut gpui_kit::Context<Shell>) -> Shell + 'static,
        ) -> Self {
            let mut cx = HeadlessAppContext::with_platform(
                gpui_kit::platform::current_platform(true).text_system(),
                Arc::new(Assets),
                gpui_kit::platform::current_headless_renderer,
            );
            cx.update(|cx| {
                gpui_kit::init(cx);
                ramflux_desktop_ui::init(cx);
                ramflux_desktop_ui::assets::load_fonts(cx).expect("bundled fonts");
                Theme::change(ThemeMode::Light, None, cx);
            });
            let (handle, shell) = cx
                .update(|cx| {
                    let bounds =
                        Bounds { origin: Point::default(), size: size(px(1440.), px(900.)) };
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            focus: false,
                            show: false,
                            ..Default::default()
                        },
                        cx,
                        move |window, cx| cx.new(|cx| make(window, cx)),
                    )
                })
                .expect("offscreen window");
            let handle = handle.downcast::<Root>().expect("Root");
            Self { cx, handle, shell, out: out.to_path_buf() }
        }

        fn play(&mut self, scenario: &ramflux_desktop_test::Scenario, ms: u64) {
            let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
            self.cx.update(|cx| {
                store.update(cx, |store, cx| {
                    store.load_scenario(scenario, cx);
                    store.advance(ms, cx);
                })
            });
            self.cx.run_until_parked();
        }

        fn advance(&mut self, ms: u64) {
            let store = self.cx.update(|cx| self.shell.read(cx).store().clone());
            self.cx.update(|cx| store.update(cx, |store, cx| store.advance(ms, cx)));
            self.cx.run_until_parked();
        }

        fn window<R>(&mut self, f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R) -> R {
            let result = self
                .cx
                .update_window(self.handle.into(), |_, window, cx| {
                    window.render_frame(cx);
                    f(window, cx)
                })
                .expect("window");
            self.cx.run_until_parked();
            result
        }

        /// Feeds the mock daemon events as its reads would report them.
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

        fn show(&mut self, context: &str) {
            let workspace = self.cx.update(|cx| self.shell.read(cx).workspace().clone());
            let id = ContextId::new(context);
            self.window(move |window, cx| {
                workspace.update(cx, |w, cx| w.select_context(Some(id), window, cx));
            });
        }

        fn route(&mut self, route: WorkspaceRoute) {
            let workspace = self.cx.update(|cx| self.shell.read(cx).workspace().clone());
            self.window(move |window, cx| {
                workspace.update(cx, |w, cx| w.navigate(route, window, cx));
            });
        }

        fn settings(&mut self, section: SettingsSection) {
            let shell = self.shell.clone();
            self.cx.update(|cx| shell.update(cx, |s, cx| s.open_settings_at(section, cx)));
            self.cx.run_until_parked();
        }

        fn close_settings(&mut self) {
            let shell = self.shell.clone();
            self.cx.update(|cx| shell.update(cx, |s, cx| s.close_settings_now(cx)));
            self.cx.run_until_parked();
        }

        /// Saves `name` in Chinese and English, light and dark, after
        /// checking that every landmark of the board is on screen.
        /// `prepare` runs after each switch (to open a popover, for one).
        fn shot_with(&mut self, name: &str, landmarks: &[&str], prepare: Option<&Prepare>) {
            // `RAMFLUX_SHOTS_ONLY=<prefix>` saves only the boards it names.
            if std::env::var("RAMFLUX_SHOTS_ONLY").is_ok_and(|only| !name.starts_with(&only)) {
                return;
            }
            let dev = self.cx.update(|cx| self.shell.read(cx).is_dev_panel_visible());
            assert!(!dev, "screenshots are taken with the developer panel closed");
            for (locale, lang) in [("zh-CN", "zh"), ("en", "en")] {
                for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
                    // Through the preferences, as the Appearance page sets
                    // them, so its controls show the painted state (G13).
                    self.cx.update(|cx| apply(locale, mode, cx));
                    if let Some(prepare) = prepare {
                        self.window(|window, cx| prepare(window, cx));
                    } else {
                        // No focus ring or hover the board does not draw:
                        // the pointer rests on the rail's empty middle.
                        self.window(|window, cx| {
                            window.blur(cx);
                            let rest = if window.try_find("navigation-rail").is_some() {
                                "navigation-rail"
                            } else {
                                "entry-header"
                            };
                            window.hover(rest, cx);
                        });
                    }
                    self.window(|_, _| {});
                    for id in landmarks {
                        let id = (*id).to_owned();
                        let shown = id.clone();
                        let found = self.window(move |window, _| {
                            window.try_find(gpui_kit::SharedString::from(id)).is_some()
                        });
                        assert!(found, "{name} ({lang}, {suffix}): landmark {shown} is missing");
                    }
                    let image = self.cx.capture_screenshot(self.handle.into()).expect("render");
                    let path = self.out.join(format!("{name}_{lang}_{suffix}.png"));
                    image.save(&path).expect("write png");
                    println!("wrote {}", path.display());
                    // An opened popover or palette is dismissed again.
                    if prepare.is_some() {
                        self.window(|window, cx| window.press("escape", cx));
                    }
                }
            }
            self.cx.update(|cx| apply("zh-CN", ThemeMode::Light, cx));
            self.cx.run_until_parked();
        }

        fn shot(&mut self, name: &str, landmarks: &[&str]) {
            self.shot_with(name, landmarks, None);
        }
    }

    /// Picks `locale` and the `mode` theme the way the Appearance page does.
    fn apply(locale: &'static str, mode: ThemeMode, cx: &mut gpui_kit::App) {
        use ramflux_desktop_navigation::theme;
        use ramflux_desktop_ui::preferences::{self, LanguageChoice, ThemeChoice};
        theme::select_mode(mode, cx);
        if let Some(info) = theme::active(cx) {
            preferences::set_theme(ThemeChoice::Named(info.id), cx);
        }
        preferences::set_language(LanguageChoice::Locale(locale), cx);
        cx.refresh_windows();
    }

    /// s02 with a pending stranger, so the strangers boards have content.
    fn with_stranger() -> ramflux_desktop_test::Scenario {
        let mut scenario = load_fixture("s02_daily").expect("fixture");
        let peer = ParticipantId::new("guzhou@node.example.org");
        let stranger = ramflux_desktop_core::Participant {
            id: peer.clone(),
            kind: ramflux_desktop_core::ParticipantKind::Human,
            display: "Gu Zhou".to_owned(),
            safety: ramflux_desktop_core::SafetyState::Unverified,
            contact: false,
            safety_number: Some("73051186442090573312".into()),
            link: ramflux_desktop_core::ContactLink::None,
            reachable: None,
            kind_claim: ramflux_desktop_core::KindClaim::None,
            name_warnings: ramflux_desktop_core::NameWarnings::default(),
            root_source: None,
        };
        let request = ContactRequest {
            id: "req-guzhou".into(),
            peer,
            direction: RequestDirection::Incoming,
            state: RequestState::Pending,
            note: None,
            safety_number: Some("73051186442090573312".into()),
            held_messages: 1,
            preview: Some("Hello, could you share last week's review notes?".into()),
            expires_at: None,
        };
        scenario.timeline.push((9, DomainEvent::ParticipantUpserted(stranger)));
        scenario.timeline.push((10, DomainEvent::ContactRequestUpserted(request)));
        scenario.timeline.sort_by_key(|(at, _)| *at);
        scenario
    }

    /// Two contacts named alike, each flagged as resembling the other.
    fn look_alikes() -> Vec<DomainEvent> {
        let a = ParticipantId::new("principal-7Hq2mK9xVbE1");
        let b = ParticipantId::new("principal-7Hq2nR4yWcF2");
        [(a.clone(), b.clone()), (b, a)]
            .into_iter()
            .map(|(id, other)| {
                DomainEvent::ParticipantUpserted(ramflux_desktop_core::Participant {
                    id,
                    kind: ramflux_desktop_core::ParticipantKind::Human,
                    display: "Mira Chen".to_owned(),
                    safety: ramflux_desktop_core::SafetyState::Unverified,
                    contact: true,
                    safety_number: None,
                    link: ramflux_desktop_core::ContactLink::Accepted,
                    reachable: Some(true),
                    kind_claim: ramflux_desktop_core::KindClaim::None,
                    name_warnings: ramflux_desktop_core::NameWarnings {
                        mixed_script: false,
                        confusable_with: Some(other),
                    },
                    root_source: None,
                })
            })
            .collect()
    }

    pub fn run() {
        let out = std::env::var_os("RAMFLUX_SHOTS_DIR").map_or_else(
            || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("design-align-shots"),
            PathBuf::from,
        );
        std::fs::create_dir_all(&out).expect("output directory");

        // Board 02 / I24: messages, a conversation open.
        let mut run = Run::open("s02_daily", &out);
        run.play(&with_stranger(), 3_000);
        run.show("c-team");
        run.shot(
            "02_messages",
            &[
                "navigation-rail",
                "stack-filters",
                "strangers-entry",
                "conversation-header",
                "composer",
            ],
        );
        // Board H01: the files tool open beside the conversation.
        run.window(|window, cx| window.click("rail-objects", cx));
        run.shot("h01_dock_files", &["dock-panel-objects", "dock-rail", "objects-cards"]);
        run.window(|window, cx| window.click("rail-objects", cx));
        // Board B09 / I11: command palette.
        run.shot_with(
            "b09_palette",
            &["palette"],
            Some(&|window: &mut Window, cx: &mut gpui_kit::App| {
                window.dispatch_action(Box::new(OpenPalette), cx)
            }),
        );
        run.window(|window, cx| window.dispatch_action(Box::new(ClosePalette), cx));
        // Board 04: the Agents section, the private conversation with Orbit.
        run.route(WorkspaceRoute::Agents);
        // UX-FIX-01 round 4 (P1-1): the roster still loading while Orbit is
        // already listed shows no loading line above the list.
        let loading = run.window(|window, _| window.try_find("agents-roster-loading").is_some());
        assert!(!loading, "no loading line above a listed agent");
        run.shot(
            "r4_agents_roster_loading",
            &["agent-roster", "agents-roster-groups", "agent-p-orbit"],
        );
        run.window(|window, cx| window.click("agent-p-orbit", cx));
        // The board's task request: help line, "Ask Orbit", the placeholder.
        run.window(|window, cx| window.click("composer-mode", cx));
        run.shot(
            "04_agent_conversation",
            &["agent-roster", "conversation-title", "composer-receiver"],
        );
        run.window(|window, cx| window.click("composer-mode", cx));
        // UX-FIX-01 round 3: the agent's chat row with its "AI" chip in the
        // list, and its cards with the "· Agent" sender line.
        run.route(WorkspaceRoute::Messages);
        run.show("c-orbit");
        run.shot("r3_agent_chat_row_and_cards", &["stack-c-orbit", "conversation-header"]);
        // UX-FIX-01 round 3: allowing an agent's tool request is confirmed
        // first, with the focus on Cancel (lead decision 10.9). The request
        // and the owner's roster are fed as the daemon reports them.
        run.inject(vec![
            DomainEvent::AgentsListed {
                records: vec![AgentRecord {
                    agent_anchor: "agent-orbit".into(),
                    custodian_anchor: "local".into(),
                    persona: AgentPersona {
                        name: "Orbit".into(),
                        avatar: "preset:spark:teal".into(),
                        responsibility: "Keeps the studio digest".into(),
                    },
                    lifecycle: AgentLifecycle::Active,
                    access: AgentAccess::owner_only(),
                    role: "named".into(),
                    base: serde_json::json!({ "id": "base-orbit" }),
                    runtime_name: "orbit".into(),
                    settings: None,
                }],
                journal_cursor: String::new(),
            },
            DomainEvent::AgentApprovalsUpdated(vec![AgentApproval {
                approval_id: "ap-1".into(),
                conversation_id: "c-orbit".into(),
                agent: "orbit".into(),
                tool: "files.delete".into(),
                preview: "Delete last week's draft of the digest".into(),
                status: "pending".into(),
                expires_at: None,
            }]),
        ]);
        run.window(|window, cx| window.click("rail-approvals", cx));
        run.window(|window, cx| window.click("agent-approval-allow-ap-1", cx));
        let focused = run.window(|window, _| window.find("confirm-cancel").focused());
        assert_eq!(focused, Some(true), "the confirmation opens on Cancel");
        run.window(|window, cx| window.press("escape", cx));
        // Round 5 (R4-M2): the agent's words are quoted apart, the tool the
        // approval grants is our own line under them.
        run.shot_with(
            "r3_agent_tool_approval_confirm",
            &[
                "agent-approval-allow-ap-1",
                "confirm-strip",
                "confirm-cancel",
                "confirm-quote",
                "confirm-detail",
            ],
            Some(&|window: &mut Window, cx: &mut gpui_kit::App| {
                window.click("agent-approval-allow-ap-1", cx);
            }),
        );
        // Round 5: a request with no preview names its tool in the sentence.
        run.inject(vec![DomainEvent::AgentApprovalsUpdated(vec![AgentApproval {
            approval_id: "ap-2".into(),
            conversation_id: "c-orbit".into(),
            agent: "orbit".into(),
            tool: "calendar.write".into(),
            preview: String::new(),
            status: "pending".into(),
            expires_at: None,
        }])]);
        run.window(|window, cx| window.click("agent-approval-allow-ap-2", cx));
        let quoted = run.window(|window, _| window.try_find("confirm-quote").is_some());
        assert!(!quoted, "no quote without a preview");
        let focused = run.window(|window, _| window.find("confirm-cancel").focused());
        assert_eq!(focused, Some(true), "the confirmation opens on Cancel");
        run.window(|window, cx| window.press("escape", cx));
        run.shot_with(
            "r5_agent_tool_approval_confirm_no_preview",
            &["agent-approval-allow-ap-2", "confirm-strip", "confirm-cancel"],
            Some(&|window: &mut Window, cx: &mut gpui_kit::App| {
                window.click("agent-approval-allow-ap-2", cx);
            }),
        );
        run.window(|window, cx| window.click("rail-approvals", cx));
        // UX-FIX-01 round 4 (P1-1): the roster once the daemon listed it.
        run.route(WorkspaceRoute::Agents);
        run.shot("r4_agents_roster_loaded", &["agent-roster", "agents-group-agent-orbit"]);
        // Board 03 / C05: groups.
        run.route(WorkspaceRoute::Groups);
        run.shot("03_groups", &["groups-search-input"]);
        // Board 07: contacts (people, strangers card, table). Two contacts
        // share a name: their short id lines tell them apart.
        run.inject(look_alikes());
        run.route(WorkspaceRoute::Contacts);
        run.shot(
            "07_contacts",
            &[
                "contacts-people",
                "contacts-strangers-table",
                "contacts-request-guzhou@node.example.org",
                "contacts-table",
                "contacts-principal-7Hq2mK9xVbE1",
                "contacts-principal-7Hq2nR4yWcF2",
            ],
        );
        // UX-FIX-01 round 4: a contact row's "…" menu (Block, Remove contact).
        run.shot_with(
            "r4_contacts_row_menu",
            &["contacts-principal-7Hq2mK9xVbE1"],
            Some(&|window: &mut Window, cx: &mut gpui_kit::App| {
                window.within("contacts-principal-7Hq2mK9xVbE1").click("contact-actions", cx);
            }),
        );
        // Round 5 (G3-2): the Contacts column's group invitation and blocked
        // sections, with one of each.
        run.inject(vec![
            DomainEvent::ParticipantUpserted(ramflux_desktop_core::Participant {
                id: ParticipantId::new("principal-Qz8vTn3wBlk1"),
                kind: ramflux_desktop_core::ParticipantKind::Human,
                display: "Ren Halvorsen".to_owned(),
                safety: ramflux_desktop_core::SafetyState::Unverified,
                contact: false,
                safety_number: None,
                link: ramflux_desktop_core::ContactLink::Blocked,
                reachable: None,
                kind_claim: ramflux_desktop_core::KindClaim::None,
                name_warnings: ramflux_desktop_core::NameWarnings::default(),
                root_source: None,
            }),
            DomainEvent::GroupInvitationsListed(vec![ramflux_desktop_core::GroupInvitation {
                group_id: "g-garden".into(),
                name: Some("Garden club".into()),
                inviter: None,
                expires_at: None,
            }]),
        ]);
        run.shot(
            "r5_contacts_invitation_and_blocked",
            &[
                "dock-contacts",
                "group-invitation-g-garden",
                "contacts-blocked-principal-Qz8vTn3wBlk1",
            ],
        );
        // Board F17 / I26: strangers, one request chosen.
        run.route(WorkspaceRoute::Strangers);
        let workspace = run.cx.update(|cx| run.shell.read(cx).workspace().clone());
        let area = run.cx.update(|cx| workspace.read(cx).strangers().clone());
        run.cx.update(|cx| area.update(cx, |a, cx| a.select(Some("req-guzhou".into()), cx)));
        run.cx.run_until_parked();
        run.shot(
            "f17_strangers",
            &["strangers-area", "stranger-header", "stranger-unverified", "stranger-accept"],
        );
        // Boards G01, G13 (and the other settings sections).
        run.route(WorkspaceRoute::Messages);
        for (name, section, landmark) in [
            ("g01_settings_account", SettingsSection::Account, "account-current"),
            ("g13_settings_appearance", SettingsSection::Appearance, "appearance-mode"),
            ("d01_settings_agents", SettingsSection::Agents, "settings-header"),
        ] {
            run.settings(section);
            run.shot(name, &["settings-header", landmark]);
            run.close_settings();
        }
        // Settings › Notifications: the default (generic) level, each other
        // level chosen, and the system refusing notifications or this build
        // unable to show any.
        {
            use ramflux_desktop_sdk::local::{NotificationStore, PreviewLevel};
            use ramflux_desktop_ui::notify::{self, NoopNotifier, Notifications, Permission};
            run.cx.update(|cx| {
                cx.set_global(Notifications::new(
                    Box::new(NoopNotifier),
                    NotificationStore::in_memory(),
                ));
            });
            run.settings(SettingsSection::Notifications);
            let landmarks = ["settings-header", "notifications-levels"];
            run.shot("g14_settings_notifications", &landmarks);
            for (name, level) in [
                ("g14b_notifications_sender_only", PreviewLevel::SenderOnly),
                ("g14c_notifications_sender_and_text", PreviewLevel::SenderAndText),
            ] {
                run.cx.update(|cx| notify::set_preview(level, cx));
                run.cx.run_until_parked();
                run.shot(name, &landmarks);
            }
            run.cx.update(|cx| notify::set_preview(PreviewLevel::Generic, cx));
            for (name, permission, landmark) in [
                ("g14d_notifications_denied", Permission::Denied, "notifications-denied"),
                (
                    "g14e_notifications_unavailable",
                    Permission::Unavailable,
                    "notifications-unavailable",
                ),
            ] {
                run.cx.update(|cx| notify::show_permission(permission, cx));
                run.cx.run_until_parked();
                run.shot(name, &["settings-header", "notifications-levels", landmark]);
            }
            run.cx.update(|cx| notify::show_permission(Permission::Unknown, cx));
            run.close_settings();
        }

        // Boards G08 / G09: devices and nodes, listed.
        let mut ops = Run::open("s03_intervention", &out);
        ops.advance(1_000);
        ops.settings(SettingsSection::Devices);
        ops.shot("g08_settings_devices", &["settings-header"]);
        ops.close_settings();
        let mut nodes = Run::open("s09_multi_account_day", &out);
        nodes.advance(2_000);
        nodes.settings(SettingsSection::Nodes);
        nodes.shot("g09_settings_nodes", &["settings-header"]);
        nodes.close_settings();
        // UX-FIX-01 round 4 (P1-1): with no agent listed yet, the roster's
        // loading line is the only content.
        nodes.route(WorkspaceRoute::Agents);
        nodes.shot("r4_agents_roster_loading_empty", &["agent-roster", "agents-roster-loading"]);
        nodes.route(WorkspaceRoute::Messages);
        // Board B01: the identity popover, two accounts (Current / Switch).
        // Round 5: every row carries its short id line, as the picker does.
        nodes.shot_with(
            "b01_account_menu",
            &["identity-menu", "identity-switch-a-work", "identity-short-a-work"],
            Some(&|window: &mut Window, cx: &mut gpui_kit::App| window.click("nav-account", cx)),
        );

        // Board 06: tasks, a proposal waiting for the user.
        let mut tasks = Run::open("s10_ai_participant", &out);
        tasks.advance(200);
        tasks.show("c-launch");
        tasks.window(|window, cx| {
            window.click("composer-input", cx);
            window.input("@Orbit can you check the launch checklist?", cx);
        });
        tasks.window(|window, cx| window.click("composer-send", cx));
        tasks.advance(1_100);
        tasks.route(WorkspaceRoute::Tasks);
        tasks.shot("06_tasks", &["tasks-area", "tasks-category-needs_me", "task-card-t-launch"]);

        // Board A01: first run, the local service step.
        let mut entry = Run::open_entry(&out);
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            entry.cx.advance_clock(std::time::Duration::from_millis(100));
            entry.cx.run_until_parked();
        }
        entry.shot("a01_entry", &["entry-header", "entry-steps", "entry-daemon-start"]);
    }
}
