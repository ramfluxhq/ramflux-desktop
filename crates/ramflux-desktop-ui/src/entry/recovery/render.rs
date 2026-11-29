// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The recovery screens. Each screen is one function of the recovery the
//! store reports; every message a person must not miss is a node with a
//! role (status or alert) whose name is its text, so assistive technology
//! and the tests read the same words the screen shows. Every screen starts
//! with the account row (name and short id); the account fingerprint is
//! only under the collapsed technical details (lead decision 10.18).

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, IntoElement, Render, Role, SharedString, Window, div, rems,
};
use ramflux_desktop_core::{
    CeremonyAccount, CeremonyFailure, Networking, PHRASE_WORDS, RecoveryCeremony, RecoveryPhase,
    check_phrase,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary, text_subheading};

use super::{RecoveryPanel, RecoveryPending, Screen};
use crate::actions::RECOVERY_CONTEXT;
use crate::entry::parts::{announced, clock, muted, ringed, short_id, warning};
use crate::i18n::{tr, tr_args};

/// The fingerprint in groups of four, for reading it under the details.
fn grouped(anchor: &str) -> String {
    let chars: Vec<char> = anchor.chars().collect();
    chars.chunks(4).map(|group| group.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// The message of a recovery that ended without a change.
fn failure_key(failure: CeremonyFailure) -> &'static str {
    crate::i18n::labels::recovery_ended_key(failure)
}

impl RecoveryPanel {
    /// The account's name as the page lists it ("Account" when unknown,
    /// never its id).
    fn name(&self, cx: &App) -> String {
        let Some(id) = &self.account else { return String::new() };
        crate::entry::display_name(self.store.read(cx).entry_store().account(id)).to_string()
    }

    /// The account being recovered, at the top of every screen: avatar,
    /// name ("Account" when unknown) and the short id line, never the id.
    fn account_row(&self, cx: &App) -> Option<AnyElement> {
        let id = self.account.as_ref()?;
        let name = self.name(cx);
        let short = short_id(id.as_str());
        Some(
            h_flex()
                .id("recovery-account")
                .role(Role::Group)
                .aria_label(crate::i18n::join(&name, &short))
                .test_support()
                .gap(space(2.))
                .items_center()
                .child(crate::avatar::avatar(
                    ramflux_desktop_navigation::row::initial(&name),
                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                    ramflux_desktop_navigation::palette(cx),
                ))
                .child(
                    v_flex()
                        .min_w_0()
                        .child(
                            div()
                                .id("recovery-account-name")
                                .text_size(text_secondary())
                                .font_semibold()
                                .child(name),
                        )
                        .child(
                            div()
                                .id("recovery-account-short-id")
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(text_caption())
                                .text_color(cx.theme().muted_foreground)
                                .child(short),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The collapsed "Technical details" with the account fingerprint the
    /// daemon named. Nothing asks the user to compare or type it.
    fn details(&self, record: &RecoveryCeremony, cx: &mut Context<Self>) -> AnyElement {
        let open = self.details;
        v_flex()
            .id("recovery-technical")
            .test_support()
            .gap(space(1.))
            .child(
                h_flex().child(
                    Button::new("recovery-details-toggle")
                        .ghost()
                        .small()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            ramflux_desktop_navigation::direction::forward_icon()
                        })
                        .label(tr("node.details"))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx))),
                ),
            )
            .when(open, |column| {
                let shown = grouped(&record.anchor);
                column.child(announced(
                    "recovery-anchor",
                    Role::Status,
                    tr_args("recovery.fingerprint.shown", &[("value", &shown)]),
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr_args("recovery.fingerprint.shown", &[("value", &shown)])),
                ))
            })
            .into_any_element()
    }

    fn heading(&self, text: SharedString, window: &Window, cx: &App) -> AnyElement {
        ringed(
            div()
                .id("recovery-heading")
                .role(Role::Heading)
                .aria_label(text.clone())
                .track_focus(&self.heading_focus)
                .test_support()
                .px(space(1.))
                .rounded(cx.theme().radius)
                .text_size(text_subheading())
                .font_semibold()
                .child(text),
            self.heading_focus.is_focused(window),
            window,
            cx,
        )
        .into_any_element()
    }

    fn cancel_button(&self, cx: &mut Context<Self>) -> Button {
        let waiting = self.pending == Some(RecoveryPending::Cancel);
        Button::new("recovery-cancel")
            .design_secondary(cx)
            .design_label(tr("recovery.cancel"))
            .loading(waiting)
            .design_disabled(waiting || self.pending == Some(RecoveryPending::Confirm), cx)
            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx)))
    }

    fn countdown(&self, record: &RecoveryCeremony, cx: &App) -> AnyElement {
        let left = clock(record.remaining_ms(self.now(cx)));
        let text = tr_args("recovery.expires_in", &[("time", &left)]);
        div()
            .id("recovery-countdown")
            .role(Role::Timer)
            .aria_label(text.clone())
            .test_support()
            .child(muted(text, cx))
            .into_any_element()
    }

    fn intro_screen(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let waiting = self.pending == Some(RecoveryPending::Begin) || self.abandon.is_some();
        v_flex()
            .id("recovery-intro")
            .test_support()
            .gap(space(3.))
            .child(self.heading(tr("recovery.intro.title"), window, cx))
            .children(self.account_row(cx))
            .child(warning("recovery-warning", "recovery.intro.warning"))
            .child(announced(
                "recovery-help",
                Role::Status,
                tr("recovery.intro.help"),
                muted(tr("recovery.intro.help"), cx),
            ))
            .children(waiting.then(|| {
                announced(
                    "recovery-starting",
                    Role::Status,
                    tr("recovery.intro.pending"),
                    h_flex()
                        .gap(space(2.))
                        .items_center()
                        .text_size(text_secondary())
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child(tr("recovery.intro.pending")),
                )
            }))
            .child(
                h_flex().justify_row_end().gap(space(2.)).child(self.cancel_button(cx)).child(
                    Button::new("recovery-continue")
                        .design_primary(cx)
                        .design_label(tr("recovery.continue"))
                        .loading(waiting)
                        .design_disabled(self.pending.is_some() || self.abandon.is_some(), cx)
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn check_screen(
        &self,
        record: &RecoveryCeremony,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The phrase is read while it is typed, to count and to name the
        // first word that cannot be one; nothing of it is kept.
        let check = check_phrase(self.phrase.read(cx).value().as_ref());
        let phrase_line = if check.tokens == 0 {
            None
        } else if let Some(number) = check.first_unknown {
            let text = tr_args("recovery.phrase.unknown", &[("number", &number.to_string())]);
            Some(announced(
                "recovery-phrase-state",
                Role::Alert,
                text.clone(),
                div().text_size(text_secondary()).text_color(cx.theme().danger).child(text),
            ))
        } else if check.tokens > PHRASE_WORDS {
            Some(announced(
                "recovery-phrase-state",
                Role::Alert,
                tr("recovery.phrase.too_many"),
                div()
                    .text_size(text_secondary())
                    .text_color(cx.theme().danger)
                    .child(tr("recovery.phrase.too_many")),
            ))
        } else {
            let text = if check.complete() {
                tr("recovery.phrase.ready")
            } else {
                tr_args("recovery.phrase.count", &[("count", &check.resolved.to_string())])
            };
            Some(announced("recovery-phrase-state", Role::Status, text.clone(), muted(text, cx)))
        };
        let field = |label: &'static str, input: &gpui_kit::Entity<_>, id: &'static str| {
            let input = Input::new(input).id(id).aria_label(tr(label));
            v_flex()
                .gap(space(1.))
                .child(muted(tr(label), cx))
                .child(crate::secret_field::no_copy(input.mask_toggle()))
        };
        v_flex()
            .id("recovery-check")
            .test_support()
            .gap(space(3.))
            .child(self.heading(tr("recovery.check.title"), window, cx))
            .children(self.account_row(cx))
            .child(field("recovery.phrase.label", &self.phrase, "recovery-phrase-input"))
            .children(phrase_line)
            .child(field(
                "recovery.passphrase.label",
                &self.passphrase,
                "recovery-passphrase-input",
            ))
            .child(muted(tr("recovery.passphrase.help"), cx))
            .child(self.countdown(record, cx))
            .child(
                h_flex().justify_row_end().gap(space(2.)).child(self.cancel_button(cx)).child(
                    Button::new("recovery-submit")
                        .design_primary(cx)
                        .design_label(tr("recovery.submit"))
                        .design_disabled(!self.can_recover(cx), cx)
                        .on_click(cx.listener(|this, _, window, cx| this.recover(window, cx))),
                ),
            )
            .child(self.details(record, cx))
            .into_any_element()
    }

    /// The one attempt was sent: nothing is typed any more, and the answer
    /// is awaited.
    fn checking_screen(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("recovery-checking")
            .test_support()
            .gap(space(3.))
            .child(self.heading(tr("recovery.check.title"), window, cx))
            .children(self.account_row(cx))
            .child(ringed(
                div()
                    .id("recovery-checking-text")
                    .role(Role::Status)
                    .aria_label(tr("recovery.confirming"))
                    .track_focus(&self.status_focus)
                    .test_support()
                    .p(space(1.))
                    .rounded(cx.theme().radius)
                    .child(
                        h_flex()
                            .gap(space(2.))
                            .items_center()
                            .text_size(text_secondary())
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new().small())
                            .child(tr("recovery.confirming")),
                    ),
                self.status_focus.is_focused(window),
                window,
                cx,
            ))
            .into_any_element()
    }

    fn done_screen(
        &self,
        account: &CeremonyAccount,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let live = account.networking == Networking::Live;
        let (state, state_text) = if live {
            ("ceremony.done.live_state", "ceremony.done.live_state_text")
        } else {
            ("ceremony.done.state", "ceremony.done.state_text")
        };
        let text = tr_args("recovery.done.text", &[("name", &account.display_name)]);
        v_flex()
            .id("recovery-done")
            .test_support()
            .gap(space(3.))
            .child(self.heading(tr("recovery.done.title"), window, cx))
            .children(self.account_row(cx))
            .child(announced(
                "recovery-state",
                Role::Status,
                tr(state_text),
                h_flex().child(if live {
                    Tag::success().child(tr(state))
                } else {
                    Tag::warning().child(tr(state))
                }),
            ))
            .child(announced(
                "recovery-done-text",
                Role::Status,
                text.clone(),
                Alert::success("recovery-done-alert", text).small(),
            ))
            .child(
                h_flex().child(
                    Button::new("recovery-done-close")
                        .design_primary(cx)
                        .design_label(tr("recovery.done.close"))
                        .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                ),
            )
            .into_any_element()
    }

    /// The recovery ended without a change.
    fn ended_screen(
        &self,
        key: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = tr(key);
        v_flex()
            .id("recovery-ended")
            .test_support()
            .gap(space(3.))
            .children(self.account_row(cx))
            .child(ringed(
                div()
                    .id("recovery-ended-text")
                    .role(Role::Alert)
                    .aria_label(text.clone())
                    .track_focus(&self.alert_focus)
                    .test_support()
                    .p(space(1.))
                    .rounded(cx.theme().radius)
                    .child(Alert::error("recovery-ended-alert", text).small()),
                self.alert_focus.is_focused(window),
                window,
                cx,
            ))
            .child(
                h_flex()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("recovery-close")
                            .design_secondary(cx)
                            .design_label(tr("recovery.close"))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .child(
                        Button::new("recovery-restart")
                            .design_primary(cx)
                            .design_label(tr("recovery.restart"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_over(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Moves keyboard focus when a screen is first drawn: to the first
    /// input to type in; to the heading, the pending line or the error of a
    /// screen with nothing to type. Never to a button: the first press after
    /// a screen appears must not be able to send or cancel anything.
    fn focus_screen(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_screen == Some(screen) {
            return;
        }
        self.focused_screen = Some(screen);
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            panel
                .update(cx, |panel, cx| match screen {
                    Screen::Check => {
                        let input = panel.phrase.clone();
                        input.update(cx, |input, cx| input.focus(window, cx));
                    }
                    Screen::Checking => window.focus(&panel.status_focus, cx),
                    Screen::Ended => window.focus(&panel.alert_focus, cx),
                    Screen::Intro | Screen::Done => window.focus(&panel.heading_focus, cx),
                })
                .ok();
        });
    }
}

impl Render for RecoveryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let record = self.record(cx);
        let (screen, body) = match record {
            // The five minutes passed: the expiry stays, whatever the
            // recovery became since it was let go.
            Some(_) if self.expired => {
                (Screen::Ended, self.ended_screen("recovery.ended.expired", window, cx))
            }
            None => (Screen::Intro, self.intro_screen(window, cx)),
            Some(record) => match record.phase.clone() {
                RecoveryPhase::Prepared if self.pending == Some(RecoveryPending::Confirm) => {
                    (Screen::Checking, self.checking_screen(window, cx))
                }
                RecoveryPhase::Prepared => (Screen::Check, self.check_screen(&record, window, cx)),
                RecoveryPhase::Recovered(account) => {
                    (Screen::Done, self.done_screen(&account, window, cx))
                }
                RecoveryPhase::Failed(failure) => {
                    (Screen::Ended, self.ended_screen(failure_key(failure), window, cx))
                }
                RecoveryPhase::Cancelled => {
                    (Screen::Ended, self.ended_screen("recovery.ended.cancelled", window, cx))
                }
            },
        };
        self.focus_screen(screen, window, cx);
        v_flex()
            .id("recovery")
            .key_context(RECOVERY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_escape))
            .test_support()
            .w_full()
            .max_w(rems(40.))
            .gap(space(3.))
            .child(body)
    }
}
