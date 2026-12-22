// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Offscreen light and dark screenshots of the MLS group admin and edge
//! states (batch M3, walk list W3-1 to W3-18) on the mock source, scenario
//! `s12_mls_groups`: join requests, member actions, the admin slot, settings
//! and push, catch-up and skip, every warning, quota and privacy delay, void,
//! removal during an action, lock during actions, the admission hint, the
//! invite presets and the M2 regressions of W3-18.
//!
//! Every walk opens its own window on a fresh scenario and drives the
//! production views with real input (clicks, typing, scrolling); the scenario
//! clock follows the test clock, so the output is deterministic. The group
//! being shown is chosen the way the groups list does it
//! (`Workspace::show_mls_group`), because the rows of the list are virtual.
//!
//! Not part of `cargo test`; run explicitly (`RAMFLUX_SHOTS_LOCALE` picks the
//! interface language, `en` by default; `RAMFLUX_SHOTS_SET=w3_03` runs one
//! walk, a comma-separated list runs several):
//!
//! ```sh
//! RAMFLUX_SHOTS_DIR=/some/dir RAMFLUX_SHOTS_LOCALE=zh-CN \
//!   cargo test -p ramflux-desktop-ui --test mls_m3_shots
//! ```

mod common;

fn main() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    shots::run();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    println!("mls m3 shots: skipped; GPUI has no headless renderer on this platform");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shots {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::base::Root;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Entity, HeadlessAppContext, Point, ScrollDelta, Window,
        WindowBounds, WindowHandle, WindowOptions, point, px, size,
    };
    use ramflux_desktop_core::mls_group::context_id;
    use ramflux_desktop_core::{
        Account, AccountId, AccountKind, DomainEvent, LockState, Networking, SecureSessions,
    };
    use ramflux_desktop_ui::AppAssets as Assets;
    use ramflux_desktop_ui::Shell;
    use ramflux_desktop_ui::workspace::WorkspaceRoute;

    struct Run {
        cx: HeadlessAppContext,
        handle: WindowHandle<Root>,
        shell: Entity<Shell>,
        out: PathBuf,
        locale: String,
    }

    impl Run {
        /// A window on a fresh `s12_mls_groups` scenario.
        fn open(out: &Path, locale: &str) -> Self {
            let mut cx = HeadlessAppContext::with_platform(
                gpui_kit::platform::current_platform(true).text_system(),
                Arc::new(Assets),
                gpui_kit::platform::current_headless_renderer,
            );
            cx.update(|cx| {
                gpui_kit::init(cx);
                ramflux_desktop_ui::init(cx);
                ramflux_desktop_ui::i18n::select_locale(locale, cx);
            });
            let (handle, shell) = cx
                .update(|cx| {
                    let bounds =
                        Bounds { origin: Point::default(), size: size(px(1280.), px(900.)) };
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            focus: false,
                            show: false,
                            ..Default::default()
                        },
                        cx,
                        |window, cx| {
                            cx.new(|cx| Shell::with_scenario("s12_mls_groups", true, window, cx))
                        },
                    )
                })
                .expect("offscreen window");
            let handle = handle.downcast::<Root>().expect("Root");
            let mut run =
                Self { cx, handle, shell, out: out.to_path_buf(), locale: locale.to_owned() };
            run.cx
                .update_window(run.handle.into(), |_, window, _| window.activate_window())
                .expect("window");
            run.advance(1_500);
            run
        }

        /// Moves the clock (and with it the scenario) forward, a step at a
        /// time so every follow-up of the views runs in between.
        fn advance(&mut self, ms: u64) {
            let mut left = ms;
            while left > 0 {
                let step = left.min(100);
                self.cx.advance_clock(Duration::from_millis(step));
                self.cx.run_until_parked();
                // A frame per step: views read the clock while they render.
                self.window(|_, _| {});
                left -= step;
            }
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

        fn click(&mut self, id: &str) {
            let id = id.to_owned();
            self.window(move |window, cx| window.click(id, cx));
        }

        fn exists(&mut self, id: &str) -> bool {
            let id = id.to_owned();
            self.window(move |window, _| window.try_find(id).is_some())
        }

        /// Whether `id` is drawn and inside the window (not only laid out
        /// in a list's overscan).
        fn in_view(&mut self, id: &str) -> bool {
            let id = id.to_owned();
            self.window(move |window, _| {
                window.try_find(id).is_some_and(|element| {
                    let bounds = element.bounds();
                    let top = f32::from(bounds.origin.y);
                    let bottom = top + f32::from(bounds.size.height);
                    element.visible() && top >= 0. && bottom <= 900.
                })
            })
        }

        /// Clicks `id`, which must be on screen.
        fn tap(&mut self, id: &str) {
            assert!(self.exists(id), "{id} is on screen");
            self.click(id);
            self.advance(100);
        }

        fn type_into(&mut self, id: &str, text: &str) {
            let id = id.to_owned();
            let text = text.to_owned();
            self.window(move |window, cx| {
                window.click(id, cx);
                window.press("secondary-a", cx);
                window.input(&text, cx);
            });
        }

        fn scroll(&mut self, id: &str, dy: f32) {
            let id = id.to_owned();
            self.window(move |window, cx| {
                window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(-dy))), cx);
            });
            self.advance(200);
        }

        fn mock<R>(&mut self, f: impl FnOnce(&mut ramflux_desktop_test::MockSource) -> R) -> R {
            let handle = self.cx.update(|cx| self.shell.read(cx).store().clone());
            self.cx.update(|cx| handle.update(cx, |h, _| f(h.mock_mut().expect("a mock"))))
        }

        /// The Groups route, then the group as a row of the list would open it.
        fn open_group(&mut self, group: &str) {
            let workspace = self.cx.update(|cx| self.shell.read(cx).workspace().clone());
            self.cx
                .update_window(self.handle.into(), |_, window, cx| {
                    workspace.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
                })
                .expect("window");
            self.advance(1_500);
            let id = context_id(group);
            self.cx
                .update_window(self.handle.into(), |_, window, cx| {
                    workspace.update(cx, |w, cx| w.show_mls_group(id, window, cx));
                })
                .expect("window");
            self.advance(600);
        }

        fn account(lock_state: LockState) -> DomainEvent {
            DomainEvent::AccountUpdated(Account {
                id: AccountId::new("local"),
                label: "Local".to_owned(),
                kind: AccountKind::HumanInteractive,
                account_anchor: None,
                custodian_account_id: None,
                node_id: None,
                device_id: None,
                lock_state,
                self_participant_id: Some(ramflux_desktop_core::ParticipantId::new("p-me")),
                secure_sessions: SecureSessions::Ready,
                networking_session: None,
                networking_custody: None,
                authority_blocked: false,
                networking_failure: None,
                networking_reason: None,
                networking: Networking::Live,
            })
        }

        /// One image per theme: `<name>_<locale>_{light,dark}.png`.
        fn shot(&mut self, name: &str) {
            for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
                self.cx.update(|cx| {
                    Theme::change(mode, None, cx);
                    cx.refresh_windows();
                });
                self.window(|_, _| {});
                let image = self.cx.capture_screenshot(self.handle.into()).expect("render");
                let path = self.out.join(format!("{name}_{}_{suffix}.png", self.locale));
                image.save(&path).expect("write png");
                println!("wrote {}", path.display());
            }
            self.cx.update(|cx| {
                Theme::change(ThemeMode::Light, None, cx);
                cx.refresh_windows();
            });
            self.cx.run_until_parked();
        }

        /// Opens the group info panel and, for an admin of an approval group,
        /// lets the first page of requests load.
        fn info(&mut self) {
            self.tap("mls-header-info");
            self.advance(500);
        }

        /// Opens the member list from the header.
        fn members(&mut self) {
            self.tap("mls-header-members-button");
            self.advance(600);
        }

        /// Opens the actions of the first member the search finds for `name`
        /// (the list shows only a few rows, so the search narrows it).
        fn member_menu(&mut self, name: &str) {
            self.type_into("mls-members-search", name);
            self.advance(300);
            let ix = (0..12)
                .find(|ix| self.exists(&format!("mls-member-menu-{ix}")))
                .unwrap_or_else(|| panic!("a member menu for {name}"));
            self.tap(&format!("mls-member-menu-{ix}"));
        }

        /// Scrolls the conversation of `group` up until `id` is in view
        /// (the wheel goes to a message row, which the scroller handles).
        /// The walk fails when `id` never comes into view: an image without
        /// its subject is not evidence.
        fn scroll_to(&mut self, group: &str, id: &str) {
            for _ in 0..24 {
                if self.in_view(id) {
                    return;
                }
                let row = (100..=300)
                    .rev()
                    .map(|n| format!("moment-mls:{group}:{n}"))
                    .find(|moment| self.exists(moment))
                    .expect("a message row on screen");
                self.scroll(&row, -120.);
            }
            panic!("{id} did not come into view in {group}");
        }

        fn confirm(&mut self) {
            self.tap("mls-confirm-ok");
        }

        /// Escape: the dialog in front closes with no action.
        fn escape(&mut self) {
            self.window(|window, cx| window.press("escape", cx));
            self.advance(100);
        }

        /// A click on the header outside the dialog in front: the scrim
        /// takes it and the dialog closes with no action.
        fn close_by_scrim(&mut self) {
            self.click("mls-header-info");
            self.advance(200);
        }

        /// The rendered account.
        fn active(&mut self) -> AccountId {
            let handle = self.cx.update(|cx| self.shell.read(cx).store().clone());
            self.cx
                .update(|cx| handle.read(cx).active_account().cloned())
                .expect("an active account")
        }

        /// Adds a second (background) account from another scenario.
        fn add_account(&mut self, id: &str, scenario: &str) {
            let handle = self.cx.update(|cx| self.shell.read(cx).store().clone());
            let scenario = ramflux_desktop_test::load_fixture(scenario).expect("a fixture");
            let id = AccountId::new(id);
            self.cx.update(|cx| {
                handle.update(cx, |h, cx| h.add_background_account(id, &scenario, cx));
            });
            self.advance(300);
        }

        /// Switches the rendered account, as the account switcher does.
        fn switch_to(&mut self, id: &AccountId) {
            let handle = self.cx.update(|cx| self.shell.read(cx).store().clone());
            self.cx.update(|cx| handle.update(cx, |h, cx| h.set_active_account(id, cx)));
            self.advance(600);
        }
    }

    /// W3-1: requests (F3-1), in Design.
    fn w3_01(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.info();
        r.shot("w3_01a_info_requests_entry");
        r.tap("mls-info-requests");
        r.advance(500);
        r.shot("w3_01b_requests_list");
        // Ana: confirmation, Approving, Adding, gone.
        r.tap("mls-request-approve-0");
        r.shot("w3_01c_approve_confirm_named");
        r.confirm();
        r.advance(100);
        r.shot("w3_01d_approving");
        r.advance(500);
        r.shot("w3_01e_adding");
        r.advance(1_000);
        r.shot("w3_01f_after_approve");
        // Ben (now first): request_not_found.
        r.tap("mls-request-approve-0");
        r.confirm();
        r.advance(600);
        r.shot("w3_01g_not_found");
        // Chen: decline.
        r.tap("mls-request-decline-0");
        r.shot("w3_01h_decline_confirm");
        r.confirm();
        r.advance(300);
        r.shot("w3_01i_declining");
        r.advance(1_200);
        r.shot("w3_01j_declined");
        // Dana (first row now): paced.
        r.tap("mls-request-approve-0");
        r.confirm();
        r.advance(500);
        r.shot("w3_01k_paced");
        // Dana's request expires 30 s after the listing.
        r.advance(30_000);
        r.shot("w3_01l_expired_and_fay");
        // The agent request and the one with no name, as confirmations.
        r.tap("mls-request-approve-2");
        r.shot("w3_01m_approve_confirm_agent");
        r.tap("mls-confirm-cancel");
        r.tap("mls-request-approve-3");
        r.shot("w3_01n_approve_confirm_unnamed");
        r.tap("mls-confirm-cancel");
        // The end of the list (Fay's pending join, listed once).
        r.scroll("mls-requests-body", 2_000.);
        r.shot("w3_01o_list_end_fay_once");
        // The entry count in the group info after the answers: a click
        // outside the dialog closes it; Group info (behind it) is in front.
        r.close_by_scrim();
        r.shot("w3_01p_info_entry_count_after_answers");
        // Approve, close at once, reopen: the row still reads in flight.
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.info();
        r.tap("mls-info-requests");
        r.advance(500);
        r.scroll("mls-requests-body", 120.);
        r.tap("mls-request-approve-4");
        r.confirm();
        r.advance(100);
        r.close_by_scrim();
        r.tap("mls-info-requests");
        r.advance(200);
        r.scroll("mls-requests-body", 120.);
        r.shot("w3_01q_reopened_while_approving");
    }

    /// W3-2: paging and page error (F3-2), in Queue.
    fn w3_02(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-queue");
        r.info();
        r.shot("w3_02a_info_more_than_200");
        r.tap("mls-info-requests");
        r.advance(500);
        r.shot("w3_02b_first_page");
        r.scroll("mls-requests-body", 30_000.);
        r.advance(800);
        r.scroll("mls-requests-body", 30_000.);
        r.shot("w3_02c_page_error");
        r.tap("mls-requests-page-retry");
        r.advance(800);
        r.scroll("mls-requests-body", 30_000.);
        r.advance(300);
        r.shot("w3_02d_second_page");
    }

    /// W3-3: owner member actions (F3-3), in Design.
    fn w3_03(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.members();
        r.shot("w3_03a_members_owner");
        // Ben becomes an admin; his event comes before the reply.
        r.member_menu("Ben");
        r.shot("w3_03b_menu_member_row");
        r.tap("mls-member-make-admin");
        r.shot("w3_03c_role_confirm");
        r.confirm();
        r.advance(150);
        r.shot("w3_03d_role_running");
        r.advance(1_500);
        r.shot("w3_03e_role_done");
        // Chen (an admin) becomes a member.
        r.member_menu("Chen");
        r.shot("w3_03f_menu_admin_row");
        r.tap("mls-member-make-member");
        r.shot("w3_03g_demote_confirm");
        r.confirm();
        r.advance(1_500);
        // Remove Dana: one tap on confirm, a second one finds no dialog.
        r.member_menu("Dana");
        r.tap("mls-member-remove");
        r.shot("w3_03h_remove_confirm");
        r.confirm();
        assert!(!r.exists("mls-confirm-ok"), "the first tap closes the confirmation");
        r.advance(500);
        r.shot("w3_03i_remove_updating");
        r.advance(3_500);
        r.shot("w3_03j_remove_done");
        // Ban Eve.
        r.member_menu("Eve");
        r.tap("mls-member-ban");
        r.shot("w3_03k_ban_confirm");
        r.confirm();
        r.advance(2_000);
        r.shot("w3_03l_ban_done");
    }

    /// W3-4: an admin and a stale role (F3-4), in Book club.
    fn w3_04(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-bookclub");
        r.advance(5_500);
        r.members();
        r.shot("w3_04a_members_admin");
        r.member_menu("Ana");
        r.shot("w3_04b_admin_menu_remove_ban_only");
        r.tap("mls-member-remove");
        r.confirm();
        r.advance(800);
        r.shot("w3_04c_not_admin_text");
        r.advance(1_500);
        r.shot("w3_04d_after_reread");
    }

    /// W3-5: the admin slot is busy (F3-5), in Design.
    fn w3_05(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.members();
        r.member_menu("Dana");
        r.tap("mls-member-remove");
        r.confirm();
        r.advance(300);
        r.member_menu("Eve");
        r.shot("w3_05a_busy_member_menu");
        r.tap("mls-header-info");
        r.advance(300);
        r.shot("w3_05b_busy_info");
    }

    /// W3-6: settings and push (F3-6).
    fn w3_06(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.info();
        r.tap("mls-info-settings");
        r.shot("w3_06a_settings");
        r.type_into("mls-settings-name", &"x".repeat(65));
        r.advance(100);
        r.tap("mls-settings-save");
        r.shot("w3_06b_name_too_long");
        r.type_into("mls-settings-name", "Design team");
        r.advance(100);
        r.tap("mls-settings-save");
        r.shot("w3_06c_saving_old_name_stays");
        r.advance(1_500);
        r.shot("w3_06d_renamed");
        // Approval off: the confirmation with the hint, then the result.
        r.tap("mls-settings-approval");
        r.shot("w3_06e_approval_off_confirm");
        r.confirm();
        r.advance(300);
        r.shot("w3_06f_approval_saving");
        r.advance(1_500);
        r.shot("w3_06g_approval_off_done");
        // Approval back on: no confirmation.
        r.tap("mls-settings-approval");
        r.advance(1_800);
        r.shot("w3_06h_approval_on_done");
        // Push in Neighbours (a member).
        let mut r = Run::open(out, locale);
        r.open_group("g-neighbours");
        r.info();
        r.shot("w3_06i_push_picker_member");
        r.tap("mls-info-push-1");
        r.advance(300);
        r.shot("w3_06j_push_saving");
        r.advance(1_200);
        r.shot("w3_06k_push_all");
        r.tap("mls-info-push-2");
        r.advance(1_500);
        r.shot("w3_06l_push_failed");
    }

    /// W3-7: catch-up, cancel, skip, late variant, indeterminate (F3-7).
    fn w3_07(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        // Skip early: the first refresh ends the catch-up 5 s after it, and a
        // skip answered after that changes nothing (the late variant below).
        r.open_group("g-bookclub");
        r.shot("w3_07a_running");
        r.tap("mls-banner-skip");
        r.shot("w3_07b_skip_dialog");
        r.tap("mls-confirm-cancel");
        r.shot("w3_07c_keep_catching_up");
        r.tap("mls-banner-skip");
        r.confirm();
        r.advance(400);
        r.shot("w3_07d_skipping");
        // Book club's own first-refresh events end its catch-up before the
        // skip is answered, so the reply changes nothing there; the rejoining
        // and idle states are taken in "Catch-up zero" below.
        r.advance(4_000);
        r.shot("w3_07f_book_club_idle_after_skip");
        let mut r = Run::open(out, locale);
        r.open_group("g-latecatch");
        r.shot("w3_07g_late_variant_running");
        r.tap("mls-banner-skip");
        r.confirm();
        r.advance(1_500);
        r.shot("w3_07h_late_variant_idle_event_first");
        r.advance(2_000);
        r.shot("w3_07i_late_variant_after_reply");
        let mut r = Run::open(out, locale);
        r.open_group("g-catch0");
        r.shot("w3_07j_indeterminate");
        r.tap("mls-banner-skip");
        r.confirm();
        r.advance(1_000);
        r.shot("w3_07e_rejoining_after_skip");
        r.advance(3_000);
        r.shot("w3_07k_catch_zero_idle_after_rejoin");
    }

    /// W3-8: every warning, a stale info read, the member view (F3-8).
    fn w3_08(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        let names = [
            "w3_08a_fork_alarm",
            "w3_08b_rejoin_pruned",
            "w3_08c_rejoin_gate_rejected",
            "w3_08d_rejoin_apply_failed",
            "w3_08e_rejoin_welcome_expired",
            "w3_08f_rejoin_state_lost",
            "w3_08g_rejoin_unknown_reason",
            "w3_08h_undecryptable",
            "w3_08i_admission_needs_online",
            "w3_08j_host_unusual",
            "w3_08k_head_commit_rejected",
            "w3_08l_unknown_code_none",
        ];
        // The warnings come 4 s apart from the first refresh, each active 3 s.
        // The group was opened 600 ms ago.
        let mut at = 600;
        for (i, name) in names.iter().enumerate() {
            let target = 1_000 + 4_000 * i as u64 + 1_500;
            r.advance(target - at);
            at = target;
            r.shot(name);
            if i == 0 {
                // A group read issued while fork_alarm is active is answered
                // after it is cleared and still lists it (the stale read).
                r.tap("mls-header-refresh");
            }
        }
        // Three stay: two banners and "+1".
        let target = 1_000 + 4_000 * 12 + 1_000;
        r.advance(target - at);
        r.shot("w3_08m_three_active_two_shown_plus_one");
        r.tap("mls-header-info");
        r.advance(300);
        r.shot("w3_08n_info_every_warning");
        // Show on the undecryptable banner: the older pages load ("Finding…"),
        // then the placeholder row comes into view.
        r.escape();
        r.advance(200);
        let show = ["mls-banner-show-0", "mls-banner-show-1"]
            .into_iter()
            .find(|id| r.exists(id))
            .expect("the undecryptable banner has Show");
        r.click(show);
        r.advance(50);
        assert!(r.exists("mls-banner-finding"), "Show reads in progress while pages load");
        r.shot("w3_08r_undecryptable_finding");
        r.advance(1_500);
        assert!(
            r.in_view("moment-mls:g-design:undecryptable"),
            "the placeholder row is in view after Show"
        );
        assert!(!r.exists("mls-banner-finding"), "Show is back once the row is found");
        r.shot("w3_08q_undecryptable_placeholder_after_show");
        // The unknown code in the group info reads the generic row (active
        // 45.0 to 48.0 s after the first refresh).
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.advance(45_500 - 600);
        r.tap("mls-header-info");
        r.advance(300);
        r.shot("w3_08p_info_unknown_code_generic_row");
        let mut r = Run::open(out, locale);
        r.open_group("g-neighbours");
        r.advance(1_800);
        r.shot("w3_08o_member_no_head_commit_rejected");
    }

    /// The timeline of Design: an agent's post with the AI marker and a post
    /// of a member with no name ("Member").
    fn w3_19(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.shot("w3_19a_timeline_agent_and_unnamed_sender");
    }

    /// W3-9: privacy delay without quota bars (F3-9).
    fn w3_09(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.shot("w3_09a_design_no_quota_bar");
        r.info();
        r.shot("w3_09b_design_info_no_commit_quota");
        let mut r = Run::open(out, locale);
        r.open_group("g-neighbours");
        r.shot("w3_09c_neighbours_no_first_day_bar");
        r.info();
        r.shot("w3_09d_neighbours_privacy_row");
        let mut r = Run::open(out, locale);
        r.open_group("g-scale");
        r.shot("w3_09e_scale_eta_hint_no_quota_line");
    }

    /// W3-10: void (F3-10).
    fn w3_10(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.scroll_to("g-design", "mls-undo-change");
        r.shot("w3_10a_head_commit_undo_entry");
        r.tap("mls-undo-change");
        r.shot("w3_10b_void_confirm");
        r.confirm();
        r.advance(200);
        r.shot("w3_10c_undoing");
        r.advance(1_500);
        r.shot("w3_10d_undone_mark_and_void_line");
        r.scroll_to("g-design", "mls-undone-mark");
        r.shot("w3_10h_undone_mark_on_voided_row");
        let mut r = Run::open(out, locale);
        r.open_group("g-stale");
        r.scroll_to("g-stale", "mls-undo-change");
        r.tap("mls-undo-change");
        r.confirm();
        r.advance(1_000);
        r.shot("w3_10e_not_head_text");
        // The banner action of head_commit_rejected (active 41.0 to 44.0 s).
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.advance(41_500 - 600);
        r.shot("w3_10f_head_commit_rejected_banner");
        r.tap("mls-banner-undo-0");
        r.shot("w3_10g_banner_action_confirm");
        r.tap("mls-confirm-cancel");
    }

    /// W3-11: removed during an action (F3-11), in Book club.
    fn w3_11(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-bookclub");
        r.advance(5_500);
        r.members();
        r.member_menu("Chen");
        r.tap("mls-member-remove");
        r.confirm();
        r.advance(600);
        r.shot("w3_11a_removing_in_flight");
        r.advance(900);
        r.shot("w3_11b_removed_read_only");
        r.advance(2_500);
        r.shot("w3_11c_late_reply_changes_nothing");
    }

    /// W3-12: lock during actions (F3-12), in Design and Book club.
    fn w3_12(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.info();
        r.tap("mls-info-requests");
        r.advance(500);
        // Eve answers after 3 s (row 4 of the list).
        r.scroll("mls-requests-body", 120.);
        r.tap("mls-request-approve-4");
        r.confirm();
        r.advance(400);
        r.shot("w3_12a_approve_in_flight");
        r.mock(|m| m.inject(0, Run::account(LockState::Locked)));
        r.advance(600);
        r.shot("w3_12b_locked");
        r.advance(4_000);
        r.mock(|m| m.inject(0, Run::account(LockState::Unlocked)));
        r.advance(1_500);
        r.shot("w3_12c_unlocked_nothing_survives");
        r.open_group("g-design");
        r.info();
        r.shot("w3_12d_reopened_info_no_stale_state");
        // Account switch with the requests screen open: a second account sees
        // nothing of the first one's, and nothing reopens on the way back.
        r.tap("mls-info-requests");
        r.advance(500);
        let first = r.active();
        r.add_account("a-work", "s09_work_account");
        r.switch_to(&AccountId::new("a-work"));
        r.shot("w3_12e_second_account_sees_nothing");
        r.switch_to(&first);
        r.shot("w3_12f_back_nothing_reopens");
    }

    /// W3-13: admission hint and requester note (F3-13).
    fn w3_13(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-open");
        r.shot("w3_13a_admission_banner");
        r.info();
        r.shot("w3_13b_info_row_with_hint_actions");
        r.tap("mls-info-hint-invite");
        r.advance(300);
        r.shot("w3_13c_hint_opens_invite_panel");
    }

    /// W3-15: invite presets (M2 F2-6), no 30-day preset.
    fn w3_15(out: &Path, locale: &str) {
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.info();
        r.tap("mls-info-invites");
        r.advance(600);
        r.shot("w3_15a_invite_presets_approval_on");
        let mut r = Run::open(out, locale);
        r.open_group("g-open");
        r.info();
        r.tap("mls-info-invites");
        r.advance(600);
        r.shot("w3_15b_invite_note_approval_off");
    }

    /// W3-18: the M2 regression walks V1, V4, V5 and V7.
    fn w3_18(out: &Path, locale: &str) {
        // V1: the groups list.
        let mut r = Run::open(out, locale);
        let workspace = r.cx.update(|cx| r.shell.read(cx).workspace().clone());
        r.cx.update_window(r.handle.into(), |_, window, cx| {
            workspace.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
        })
        .expect("window");
        r.advance(1_500);
        r.shot("w3_18a_v1_groups_list");
        r.scroll("mls-groups-section", 60_000.);
        r.advance(600);
        r.scroll("mls-groups-section", 60_000.);
        r.shot("w3_18b_v1_list_end");
        // V4: a send.
        let mut r = Run::open(out, locale);
        r.open_group("g-neighbours");
        r.type_into("composer-input", "Hello");
        r.advance(100);
        r.tap("composer-send");
        r.advance(600);
        r.shot("w3_18c_v4_send");
        // V5: joining by link.
        let mut r = Run::open(out, locale);
        let workspace = r.cx.update(|cx| r.shell.read(cx).workspace().clone());
        r.cx.update_window(r.handle.into(), |_, window, cx| {
            workspace.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
        })
        .expect("window");
        r.advance(1_500);
        r.tap("mls-groups-join");
        r.shot("w3_18d_v5_join_sheet");
        // V7: events after the second refresh (Design).
        let mut r = Run::open(out, locale);
        r.open_group("g-design");
        r.advance(6_000);
        r.tap("mls-header-refresh");
        r.advance(6_000);
        r.shot("w3_18e_v7_events_after_second_refresh");
    }

    /// A walk: its name and the function that renders it.
    type Walk = (&'static str, fn(&Path, &str));

    pub fn run() {
        let out = std::env::var_os("RAMFLUX_SHOTS_DIR").map_or_else(
            || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mls-m3-shots"),
            PathBuf::from,
        );
        let locale = std::env::var("RAMFLUX_SHOTS_LOCALE").unwrap_or_else(|_| "en".to_owned());
        std::fs::create_dir_all(&out).expect("output directory");
        let walks: [Walk; 16] = [
            ("w3_01", w3_01),
            ("w3_02", w3_02),
            ("w3_03", w3_03),
            ("w3_04", w3_04),
            ("w3_05", w3_05),
            ("w3_06", w3_06),
            ("w3_07", w3_07),
            ("w3_08", w3_08),
            ("w3_09", w3_09),
            ("w3_10", w3_10),
            ("w3_11", w3_11),
            ("w3_12", w3_12),
            ("w3_13", w3_13),
            ("w3_15", w3_15),
            ("w3_18", w3_18),
            ("w3_19", w3_19),
        ];
        let chosen = std::env::var("RAMFLUX_SHOTS_SET").unwrap_or_default();
        for (name, walk) in walks {
            if chosen.is_empty() || chosen.split(',').any(|c| c == name) {
                walk(&out, &locale);
            }
        }
    }
}
