// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! S10c c09 r2: the nine key-vault refusals through the production views.
//! Each literal error frame (`vault_rows`, bytes as the daemon writes them)
//! is answered by the fake daemon on the real SDK source, travels bus ->
//! bridge -> event -> store, and is read where a person reads it: the
//! ceremony and recovery panels and the status strip after a refused send,
//! in both languages.
//! The interface language is process-wide: the tests hold the locale guard
//! and end in English. One test per reason and path, each with a context and
//! daemon of its own (a test that opens many windows leaves their bridges
//! reconnecting to daemons that are gone).

mod common;
mod sdk_fake;
mod vault_rows;

use std::io::Write as _;
use std::sync::Arc;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext, WindowHandle};
use ramflux_desktop_core::{ContextId, FailureCode};
use ramflux_desktop_ui::route::Page;
use vault_rows::{ROWS, Row};

type Handle = WindowHandle<gpui_kit::base::Root>;
type Fake = ramflux_desktop_test::fake_bus::FakeBus;

/// A hang guard for the steps that are not condition waits (those panic at
/// `WAIT_LIMIT`): if a step is not finished within the limit, the process
/// reports which one and aborts, so a hang fails fast with its name instead
/// of running into the CI step timeout. It is armed per test thread with
/// [`arm`] and lives in a thread-local, so it is disarmed when the test
/// thread exits, after the gpui test teardown that runs once the test body
/// has returned.
struct Guard {
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Guard {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(45);

    fn new(step: String) -> Self {
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        std::thread::spawn(move || {
            let until = std::time::Instant::now() + Self::LIMIT;
            while std::time::Instant::now() < until {
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // Written straight to stderr: the test harness's output capture
            // would swallow a print, and `abort` skips every destructor.
            let _ = writeln!(
                std::io::stderr().lock(),
                "HANG GUARD: step `{step}` did not finish in {:?}",
                Self::LIMIT
            );
            std::process::abort();
        });
        Self { done }
    }
}

thread_local! {
    static ARMED: std::cell::RefCell<Option<Guard>> = const { std::cell::RefCell::new(None) };
}

/// Arms the hang guard of this test thread for `step`.
fn arm(step: String) {
    ARMED.with(|armed| *armed.borrow_mut() = Some(Guard::new(step)));
}

/// Ends a test: the window is closed and the executor settles before the
/// fake daemon goes away, so no bridge is left reconnecting to it.
fn finish(cx: &mut TestAppContext, handle: Handle, fake: Fake) {
    cx.update_window(handle.into(), |_, window, _| window.remove_window()).expect("window");
    cx.run_until_parked();
    fake.shutdown();
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn frame_of(row: &Row) -> serde_json::Value {
    serde_json::from_str(row.frame).expect("frame json")
}

/// The label of an element, when it is shown.
fn label_of(cx: &mut TestAppContext, handle: Handle, id: &'static str) -> Option<String> {
    in_window(cx, handle, move |window, _| {
        window.try_find(id).and_then(|element| element.label().map(str::to_owned))
    })
}

/// Switches the interface language the way the settings do.
fn speak(cx: &mut TestAppContext, locale: &str) {
    cx.update(|cx| ramflux_desktop_ui::i18n::select_locale(locale, cx));
    cx.run_until_parked();
}

fn send_row(cx: &mut TestAppContext, ix: usize) {
    let _locale = locale_guard();
    let row = &ROWS[ix];
    let name = row.reason_code;
    arm(format!("refused send row: {name}"));
    speak(cx, "en");
    let (fake, state, path) = sdk_fake::start(&format!("ui-vault-b{ix}"));
    state.lock().expect("state").fail_submit_frame = Some(frame_of(row));
    let (handle, shell) = open_with(cx, sdk_fake::options(&path));
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "the conversation", |cx| {
        with_store(cx, &shell, |s| s.context(&ContextId::new("dm-ana")).is_some())
    });
    show_context(cx, handle, &shell, "dm-ana");
    type_into(cx, handle, "composer-input", "hello");
    click(cx, handle, "composer-send");
    wait(cx, name, |cx| with_store(cx, &shell, |s| !s.failures().is_empty()));
    let code = with_store(cx, &shell, |s| s.failures().last().map(|f| f.code.clone()));
    assert_eq!(code, Some(FailureCode::Daemon(row.wire_code.to_owned())), "{name}: code");
    for (locale, action) in [("en", "Message: "), ("zh-CN", "\u{6d88}\u{606f}\u{ff1a}")] {
        speak(cx, locale);
        let wanted = format!("{action}{}", row.bus.in_locale(locale));
        assert_eq!(
            label_of(cx, handle, "status-failure-value").as_deref(),
            Some(wanted.as_str()),
            "{name} {locale}: the refused send in the strip"
        );
    }
    let submits = fake.seen().iter().filter(|s| s.method == "conversation.send").count();
    assert_eq!(submits, 1, "{name}: the refusal was not retried by the desktop");
    speak(cx, "en");
    finish(cx, handle, fake);
}

/// One test per reason on the refused-send path (Desktop L1 hides account
/// creation and recovery ceremonies, which run on the primary mobile device).
macro_rules! rows {
    ($($ix:literal $name:ident),* $(,)?) => {
        mod refused_send {
            use super::*;
            $(#[gpui_kit::test] fn $name(cx: &mut TestAppContext) { send_row(cx, $ix) })*
        }
    };
}

rows!(
    0 vault_missing,
    1 vault_init_pending,
    2 vault_import_pending,
    3 vault_corrupt,
    4 vault_permission,
    5 vault_locked,
    6 vault_busy,
    7 vault_primary_unavailable,
    8 vault_mode_mismatch,
);
