// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The daemon step: no daemon answers yet.
//!
//! On a live source, while the launcher is automatically starting (or starting
//! on request) the local service, the step smoothly shows its starting progress
//! instead of an offline offer. When no daemon is running and auto-start is off
//! or the user stopped it, the step says no local service answers and offers
//! "Start local daemon". Without a daemon program the offer is disabled and an
//! alert points to Settings › Diagnostics; a failed or crashed start is said in
//! one sentence and can be retried. Paths (socket, program, data folder, output
//! log) and the exact reason of a failure (an exit status) are technical
//! details: they sit in a collapsed "Technical details" disclosure, never on
//! the page itself (D-1).
//!
//! Playing scenarios, the step only shows the wait.

use crate::style::DesignButton as _;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use std::path::Path;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, IntoElement, SharedString, div};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_sdk::local::{DaemonBinary, LaunchError};

use super::EntryPage;
use crate::actions::{OpenDiagnosticsSettings, StartLocalDaemon};
use crate::i18n::{backend_text, tr, tr_args};
use crate::launch::{LaunchFailure, LaunchState};

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// The localized reason a start failed.
pub fn failure_text(failure: &LaunchFailure) -> SharedString {
    match failure {
        LaunchFailure::Launch(LaunchError::BinaryMissing) => tr("entry.daemon.missing"),
        LaunchFailure::Launch(LaunchError::BinaryNotFound(path)) => {
            tr_args("entry.daemon.not_found", &[("path", &shown(path))])
        }
        LaunchFailure::Launch(LaunchError::NotExecutable(path)) => {
            tr_args("entry.daemon.not_executable", &[("path", &shown(path))])
        }
        LaunchFailure::Launch(LaunchError::NoDataDir) => tr("entry.daemon.no_data_dir"),
        LaunchFailure::Launch(LaunchError::Spawn(error)) => {
            tr_args("entry.daemon.spawn_failed", &[("error", error)])
        }
        LaunchFailure::Exited(code) => {
            let status =
                code.map_or_else(|| tr("entry.daemon.signal").to_string(), |c| c.to_string());
            tr_args("entry.daemon.exited", &[("status", &status)])
        }
        LaunchFailure::Stop(reason) => {
            tr_args("entry.daemon.stop_failed", &[("reason", &backend_text(reason))])
        }
    }
}

fn muted_line(id: &'static str, text: SharedString, mono: bool, cx: &App) -> AnyElement {
    div()
        .id(id)
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .when(mono, |line| line.font_family(cx.theme().mono_font_family.clone()))
        .child(text)
        .test_support()
        .into_any_element()
}

/// An alert under a stable, test-visible id.
fn alert_box(id: &'static str, alert: Alert) -> AnyElement {
    div().id(id).child(alert).test_support().into_any_element()
}

impl EntryPage {
    pub(super) fn render_daemon(&self, cx: &mut Context<Self>) -> AnyElement {
        let launcher = self.launcher.read(cx);
        let Some(socket) = launcher.socket(cx) else {
            return self.render_daemon_wait(cx);
        };
        let state = launcher.state().clone();
        let auto_starting = launcher.is_auto_starting();
        let connecting_external = launcher.is_connecting_external();
        let binary = launcher.binary();
        let data_dir = launcher.data_dir();
        let log = launcher.daemon_log();
        let starting_or_connecting = auto_starting
            || connecting_external
            || matches!(
                state,
                LaunchState::Starting { .. }
                    | LaunchState::Running { .. }
                    | LaunchState::Stopping { .. }
            );
        let starting_key = if auto_starting || matches!(state, LaunchState::Starting { .. }) {
            "entry.daemon.starting"
        } else {
            "entry.daemon.connecting"
        };
        let (title_key, subtitle_key) = if starting_or_connecting {
            (starting_key, "entry.daemon.help")
        } else {
            ("entry.daemon.none", "entry.daemon.request_only")
        };
        // Design A01: the state on a tip bar, then the socket as a field.
        let palette = ramflux_desktop_navigation::palette(cx);
        let header = v_flex().gap(gpui_kit::rems(24.0 / 15.0)).child(
            v_flex()
                .id("entry-daemon-state")
                .test_support()
                .gap(space(1.))
                .p(space(4.))
                .rounded(gpui_kit::rems(palette.radius_md / 15.0))
                .bg(palette.surface)
                .child(
                    div()
                        .text_size(gpui_kit::rems(palette.size_body / 15.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(tr(title_key)),
                )
                .child(
                    div()
                        .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                        .text_color(palette.secondary)
                        .child(tr(subtitle_key)),
                ),
        );
        let body = if starting_or_connecting {
            h_flex()
                .id("entry-daemon-starting")
                .gap(space(3.))
                .child(Spinner::new())
                .child(
                    v_flex()
                        .gap(space(1.))
                        .child(div().text_size(text_secondary()).child(tr(starting_key))),
                )
                .test_support()
                .into_any_element()
        } else {
            self.render_daemon_offer(&state, &binary, cx)
        };
        // The technical details: the failure's exact reason, then the paths.
        let failure = match &state {
            LaunchState::Failed(failure) => Some(failure_text(failure)),
            _ => None,
        };
        let lines: Vec<AnyElement> = failure
            .map(|reason| muted_line("entry-daemon-reason", reason, false, cx))
            .into_iter()
            .chain(std::iter::once(muted_line(
                "entry-daemon-socket",
                tr_args("entry.daemon.none_help", &[("path", &shown(&socket))]),
                true,
                cx,
            )))
            .chain(binary.path().map(|path| {
                muted_line(
                    "entry-daemon-binary",
                    tr_args("entry.daemon.runs", &[("path", &shown(path))]),
                    true,
                    cx,
                )
            }))
            .chain(data_dir.as_deref().map(|dir| {
                muted_line(
                    "entry-daemon-data",
                    tr_args("entry.daemon.data", &[("path", &shown(dir))]),
                    true,
                    cx,
                )
            }))
            .chain(log.map(|log| {
                muted_line(
                    "entry-daemon-log",
                    tr_args("entry.daemon.output", &[("path", &shown(&log))]),
                    true,
                    cx,
                )
            }))
            .collect();
        let open = self.daemon_details;
        let details = v_flex()
            .id("entry-daemon-technical")
            .test_support()
            .gap(space(2.))
            .child(
                h_flex().child(
                    gpui_kit::component::button::Button::new("entry-daemon-details-toggle")
                        .ghost()
                        .small()
                        .icon(if open {
                            gpui_kit::component::IconName::ChevronDown
                        } else {
                            ramflux_desktop_navigation::direction::forward_icon()
                        })
                        .label(tr("node.details"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.daemon_details = !this.daemon_details;
                            cx.notify();
                        })),
                ),
            )
            .when(open, |column| column.child(v_flex().gap(space(1.)).children(lines)));
        v_flex()
            .id("entry-daemon")
            .gap(space(4.))
            .child(header)
            .child(body)
            .child(details)
            .test_support()
            .into_any_element()
    }

    fn render_daemon_offer(
        &self,
        state: &LaunchState,
        binary: &DaemonBinary,
        cx: &App,
    ) -> AnyElement {
        let failure = match state {
            LaunchState::Failed(failure) => Some(failure),
            _ => None,
        };
        let missing = binary.path().is_none();
        let alert = if failure.is_some() {
            Some(alert_box(
                "entry-daemon-failed",
                // One sentence on the page; the reason (an exit status, a
                // path) is in the technical details.
                Alert::error("entry-daemon-failed-alert", tr("entry.daemon.failed_body"))
                    .title(tr("entry.daemon.failed_title")),
            ))
        } else if missing {
            Some(alert_box(
                "entry-daemon-missing",
                Alert::warning("entry-daemon-missing-alert", tr("entry.daemon.missing"))
                    .title(tr("entry.daemon.missing_title")),
            ))
        } else {
            None
        };
        let start_label =
            if failure.is_some() { "entry.daemon.retry" } else { "entry.daemon.start" };
        v_flex()
            .gap(space(3.))
            .children(alert)
            .child(
                h_flex()
                    .gap(space(2.))
                    .child(
                        crate::style::secondary_button("entry-daemon-settings", cx)
                            .label(tr("entry.daemon.settings"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenDiagnosticsSettings), cx);
                            }),
                    )
                    .child(
                        crate::style::primary_button("entry-daemon-start", cx)
                            .label(tr(start_label))
                            .design_disabled(missing, cx)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(StartLocalDaemon), cx);
                            }),
                    ),
            )
            .child(muted_line(
                "entry-daemon-on-request",
                tr("entry.daemon.only_on_request"),
                false,
                cx,
            ))
            .into_any_element()
    }

    /// Scenarios: the daemon is simulated; only the wait is shown.
    fn render_daemon_wait(&self, cx: &App) -> AnyElement {
        h_flex()
            .id("entry-daemon")
            .gap(space(3.))
            .child(Spinner::new())
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(div().text_size(text_secondary()).child(tr("entry.daemon.waiting")))
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("entry.daemon.help")),
                    ),
            )
            .test_support()
            .into_any_element()
    }
}
