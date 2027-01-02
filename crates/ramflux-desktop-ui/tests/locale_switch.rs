// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! UI integration test of a language switch from Settings › Appearance: the
//! text the window keeps from the moment it was built (input placeholders,
//! the conversation's day headers) follows the selected locale at once, both
//! ways.
//!
//! Its own test binary: the locale is process-wide, so switching it must not
//! race the other UI tests.

mod common;

use common::*;
use gpui_kit::component::input::InputState;
use gpui_kit::test::TestEventExt as _;
use gpui_kit::test::TestQueryExt as _;
use gpui_kit::{Entity, MouseButton, SharedString, TestAppContext};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::route::Page;
use ramflux_desktop_ui::settings::SettingsSection;

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

/// Clicks the element whose accessible label is `label`.
fn click_label(cx: &mut TestAppContext, handle: Handle, label: &str) {
    let label = label.to_owned();
    in_window(cx, handle, move |window, cx| {
        let center = window.find_by_label(&label).bounds().center();
        window.pointer_down(center, MouseButton::Left, cx);
        window.pointer_up(center, MouseButton::Left, cx);
    });
}

/// Picks `locale` (the code) in the language dropdown of the open
/// Appearance section.
fn pick_language(cx: &mut TestAppContext, handle: Handle, locale: &str) {
    let current = if i18n::locale() == "en" { "locale.name.en" } else { "locale.name.zh_cn" };
    let target = if locale == "en" { "locale.name.en" } else { "locale.name.zh_cn" };
    click_label(cx, handle, &format!("{}: {}", tr("settings.language"), tr(current)));
    click_label(cx, handle, &tr(target));
    assert_eq!(i18n::locale(), locale, "the dropdown selected {locale}");
}

/// The placeholders of window-level inputs: the composer, the entry
/// passphrase and the settings passphrases.
fn placeholders(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<SharedString> {
    cx.update(|cx| {
        let shell = shell.read(cx);
        let composer = shell.workspace().read(cx).composer().read(cx);
        let mut labels = vec![composer.input().read(cx).presentation().placeholder().clone()];
        let mut inputs: Vec<Entity<InputState>> = Vec::new();
        inputs.push(shell.entry().read(cx).passphrase().clone());
        let settings = shell.settings().read(cx);
        inputs.extend(settings.rotate_inputs().into_iter().cloned());
        labels
            .extend(inputs.iter().map(|input| input.read(cx).presentation().placeholder().clone()));
        labels
    })
}

/// The relative-day words of the day headers shown in the conversation
/// (a header reads "Today · Nov 10": the word before the separator).
fn day_headers(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<String> {
    let workspace = workspace(cx, shell);
    cx.update(|cx| {
        let conversation = workspace.read(cx).conversation().read(cx);
        conversation
            .day_headers()
            .into_iter()
            .flatten()
            .map(|h| h.split(" · ").next().unwrap_or_default().to_owned())
            .collect()
    })
}

/// The day headers of s02's design team, translated in the active locale.
fn expected_days() -> Vec<String> {
    ["clock.yesterday", "clock.today"].into_iter().map(|key| tr(key).to_string()).collect()
}

/// What [`placeholders`] reads, translated in the active locale.
fn expected() -> Vec<SharedString> {
    [
        "composer.placeholder",
        "entry.account.passphrase",
        "settings.account.current",
        "settings.account.next",
        "settings.account.repeat",
    ]
    .into_iter()
    .map(tr)
    .collect()
}

#[gpui_kit::test]
fn window_strings_follow_a_language_switch_both_ways(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1_000);
    assert_eq!(page(cx, &shell), Page::Workspace);
    assert_eq!(i18n::locale(), i18n::DEFAULT_LOCALE);
    show_context(cx, handle, &shell, "c-team");
    let chinese = expected();
    let chinese_days = expected_days();
    assert_eq!(placeholders(cx, &shell), chinese, "built in the default locale");
    assert_eq!(day_headers(cx, &shell), chinese_days);

    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Appearance, cx))
    });
    cx.run_until_parked();
    pick_language(cx, handle, "en");
    let english = expected();
    assert_eq!(english[0].as_ref(), "Write a message…");
    assert_ne!(english, chinese);
    assert_eq!(placeholders(cx, &shell), english, "switched to English without a restart");
    assert_eq!(day_headers(cx, &shell), ["Yesterday", "Today"], "rows are built again");

    pick_language(cx, handle, "zh-CN");
    assert_eq!(placeholders(cx, &shell), chinese, "switched back to Chinese");
    assert_eq!(day_headers(cx, &shell), chinese_days);
}

#[gpui_kit::test]
fn language_selector_stays_in_sync_with_active_locale(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1_000);
    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Appearance, cx))
    });
    cx.run_until_parked();

    let shows = |cx: &mut TestAppContext, label: &str| {
        let label = label.to_owned();
        in_window(cx, handle, move |window, _| window.try_find_by_label(&label).is_some())
    };
    let field = |value: &str| format!("{}: {value}", tr("settings.language"));

    // Positive control: zh-CN active -> UI renders Chinese and dropdown shows zh-CN endonym.
    assert_eq!(i18n::locale(), "zh-CN");
    assert!(
        shows(cx, &field(&tr("locale.name.zh_cn"))),
        "zh-CN must render Simplified Chinese selector label"
    );

    // Negative control 1: direct i18n::select_locale("en", cx) must NOT leave
    // the Settings language selector stuck on zh-CN while the UI renders English.
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();
    assert_eq!(i18n::locale(), "en");
    assert_eq!(
        cx.update(|cx| ramflux_desktop_ui::preferences::language_choice(cx)),
        ramflux_desktop_ui::preferences::LanguageChoice::Locale("en"),
        "preferences::language_choice must reconcile with active i18n locale"
    );
    assert!(
        shows(cx, "Interface language: English"),
        "English UI must display English in the language selector"
    );
    let wrong_zh_label = format!("Interface language: {}", tr("locale.name.zh_cn"));
    assert!(
        !shows(cx, &wrong_zh_label),
        "selector must never show the zh-CN endonym while the UI renders English"
    );

    // Negative control 2: even a bare i18n::set_locale("zh-CN") without cx must not
    // let preferences::language_choice disagree with i18n::current_locale().
    i18n::set_locale("zh-CN");
    cx.update(|cx| cx.refresh_windows());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| ramflux_desktop_ui::preferences::language_choice(cx)),
        ramflux_desktop_ui::preferences::LanguageChoice::Locale("zh-CN"),
        "single source of truth must reconcile bare i18n::set_locale"
    );
    assert!(shows(cx, &field(&tr("locale.name.zh_cn"))));
}
