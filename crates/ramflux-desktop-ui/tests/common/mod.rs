// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Window setup and helpers shared by the UI integration tests.

#![allow(dead_code)]

use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, Entity, Point, TestAppContext, Window, WindowBounds, WindowHandle,
    WindowOptions, px, size,
};
use ramflux_desktop_core::{JsonValue, Store};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::app::StoreHandle;
use ramflux_desktop_ui::route::Page;
use ramflux_desktop_ui::workspace::Workspace;

/// Serializes the tests of one binary that select the process-wide locale:
/// hold the guard for the whole test, and end it in English.
pub fn locale_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCALE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCALE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The window handle and the production root view.
pub type Opened = (WindowHandle<Root>, Entity<Shell>);

/// How long a condition-based wait on real threads or processes may take
/// before the test fails. It only bounds a failure; no test asserts speed.
#[allow(dead_code)]
pub const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// Opens the production window root playing `scenario` with a running clock.
pub fn open(cx: &mut TestAppContext, scenario: &str) -> Opened {
    cx.update(|cx| {
        gpui_kit::init(cx);
        ramflux_desktop_ui::init(cx);
    });
    let name = scenario.to_owned();
    let (handle, shell) = cx.update(|cx| {
        let bounds = Bounds { origin: Point::default(), size: size(px(1280.), px(860.)) };
        let (window, shell) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| Shell::with_scenario(&name, true, window, cx)),
        )
        .expect("open window");
        (window.downcast::<Root>().expect("Root"), shell)
    });
    cx.run_until_parked();
    (handle, shell)
}

/// Opens the production window root playing `scenario`, `width` pixels wide.
pub fn open_width(cx: &mut TestAppContext, scenario: &str, width: f32) -> Opened {
    cx.update(|cx| {
        gpui_kit::init(cx);
        ramflux_desktop_ui::init(cx);
    });
    let name = scenario.to_owned();
    let (handle, shell) = cx.update(|cx| {
        let bounds = Bounds { origin: Point::default(), size: size(px(width), px(860.)) };
        let (window, shell) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| Shell::with_scenario(&name, true, window, cx)),
        )
        .expect("open window");
        (window.downcast::<Root>().expect("Root"), shell)
    });
    cx.run_until_parked();
    (handle, shell)
}

/// Opens the production window root set up by `options`.
pub fn open_with(
    cx: &mut TestAppContext,
    options: ramflux_desktop_ui::shell::ShellOptions,
) -> Opened {
    open_sized(cx, options, 860.)
}

/// Opens the production window, `height` pixels tall (for pages whose
/// lower groups a test operates).
pub fn open_sized(
    cx: &mut TestAppContext,
    options: ramflux_desktop_ui::shell::ShellOptions,
    height: f32,
) -> Opened {
    open_at(cx, options, 1280., height)
}

/// Opens the production window `width` by `height` pixels (the minimum
/// window size, for what a narrow window must still show).
pub fn open_at(
    cx: &mut TestAppContext,
    options: ramflux_desktop_ui::shell::ShellOptions,
    width: f32,
    height: f32,
) -> Opened {
    if matches!(&options.source, ramflux_desktop_ui::shell::SourceChoice::Rfd(_)) {
        // The SDK bridge performs real I/O and wakes this executor from its
        // own thread. GPUI's mixed-I/O mode explicitly permits those wakes.
        cx.executor().allow_parking();
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        ramflux_desktop_ui::init(cx);
    });
    let (handle, shell) = cx.update(|cx| {
        let bounds = Bounds { origin: Point::default(), size: size(px(width), px(height)) };
        let (window, shell) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| Shell::with_options(options, window, cx)),
        )
        .expect("open window");
        (window.downcast::<Root>().expect("Root"), shell)
    });
    cx.run_until_parked();
    (handle, shell)
}

/// Moves the GPUI test clock (and so the scenario clock) forward.
pub fn advance(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

/// Runs `f` inside the window with a fresh frame.
pub fn in_window<R>(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R,
) -> R {
    let result = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            f(window, cx)
        })
        .expect("window");
    cx.run_until_parked();
    result
}

/// Clicks an element by id. A control below the fold of the entry page
/// (its column scrolls; how far depends on the platform's title bar and
/// text metrics) is scrolled into view first, as a user would.
pub fn click(cx: &mut TestAppContext, handle: WindowHandle<Root>, id: &'static str) {
    reveal_on_entry(cx, handle, id);
    in_window(cx, handle, |window, cx| window.click(id, cx));
}

fn reveal_on_entry(cx: &mut TestAppContext, handle: WindowHandle<Root>, id: &'static str) {
    for _ in 0..40 {
        // Hidden also when only a sliver shows at the window's bottom edge:
        // a click lands on the control's centre, which must be on screen.
        let hidden = in_window(cx, handle, |window, _| {
            let found = window.find_all(id);
            let bottom = window.viewport_size().height;
            found.len() == 1
                && (!found[0].visible() || found[0].bounds().bottom() > bottom)
                && window.try_find("entry").is_some_and(|entry| entry.visible())
        });
        if !hidden {
            return;
        }
        in_window(cx, handle, |window, cx| {
            let delta = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                gpui_kit::px(0.),
                gpui_kit::px(-120.),
            ));
            window.scroll("entry", delta, cx);
        });
    }
}

/// Clicks an element by id inside the element `scope`.
pub fn click_in(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    scope: &str,
    id: &'static str,
) {
    let scope = scope.to_owned();
    in_window(cx, handle, move |window, cx| window.within(scope).click(id, cx));
}

/// Focuses an input by id and types `text`.
pub fn type_into(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    id: &'static str,
    text: &str,
) {
    let text = text.to_owned();
    in_window(cx, handle, move |window, cx| {
        window.click(id, cx);
        window.input(&text, cx);
    });
}

/// Whether an element with `id` was painted in the last frame.
pub fn exists(cx: &mut TestAppContext, handle: WindowHandle<Root>, id: &str) -> bool {
    let id = id.to_owned();
    in_window(cx, handle, move |window, _| window.try_find(id).is_some())
}

/// Whether an element labeled `label` was painted in the last frame.
pub fn has_label(cx: &mut TestAppContext, handle: WindowHandle<Root>, label: &str) -> bool {
    let label = label.to_owned();
    in_window(cx, handle, move |window, _| !window.find_all_by_label(&label).is_empty())
}

/// Clicks the Confirm button of the open confirm strip once.
pub fn tap_confirm(cx: &mut TestAppContext, handle: WindowHandle<Root>) {
    click(cx, handle, "confirm-accept");
}

pub fn store_handle(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<StoreHandle> {
    cx.update(|cx| shell.read(cx).store().clone())
}

pub fn workspace(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<Workspace> {
    cx.update(|cx| shell.read(cx).workspace().clone())
}

pub fn page(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Page {
    cx.update(|cx| shell.read(cx).page())
}

/// Lets real worker threads answer while the GPUI test clock advances.
pub fn wait(
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let limit = std::time::Instant::now() + WAIT_LIMIT;
    while !done(cx) {
        assert!(std::time::Instant::now() < limit, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 50);
    }
}

/// Waits for completed context listings and the workspace's initial selection.
pub fn wait_for_workspace(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    wait(cx, "workspace ready", |cx| workspace_ready(cx, shell));
}

fn workspace_ready(cx: &mut TestAppContext, shell: &Entity<Shell>) -> bool {
    cx.update(|cx| {
        let shell = shell.read(cx);
        let store = shell.store().read(cx).store();
        shell.page() == Page::Workspace
            && store.is_listed(ramflux_desktop_core::Listing::Contexts)
            && (store.contexts().next().is_none()
                || shell.workspace().read(cx).current_context().is_some())
    })
}

/// Reads the active store.
pub fn with_store<R>(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    f: impl FnOnce(&Store) -> R,
) -> R {
    cx.update(|cx| f(shell.read(cx).store().read(cx).store()))
}

/// Labels of every effect the active source received.
pub fn effects(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<String> {
    bodies(cx, shell).into_iter().map(|(label, _)| label).collect()
}

/// Read-only calls a view makes when it opens a direct conversation or a
/// contact (the identity state and the conversation's security). They change
/// nothing, so "nothing was sent" assertions do not count them; accepting a
/// change (`identity.accept_change`) stays visible.
fn is_identity_read(label: &str) -> bool {
    matches!(label, "identity.status" | "conversation.security")
}

/// Read-only calls the MLS groups list makes when the Groups route opens
/// (the group list and the join requests the SDK holds). They change
/// nothing, so "nothing was sent" assertions do not count them.
fn is_mls_read(label: &str) -> bool {
    matches!(label, "mls_group.list" | "mls_group.join.pending")
}

/// Card runtime calls that only keep a drawn card alive (open on render,
/// update, present, suspend, resume, dispose). They carry no user intent, so
/// "nothing was sent" assertions do not count them; `card.session.event`,
/// `.slot` and `.submit` stay visible.
fn is_card_lifecycle(label: &str) -> bool {
    matches!(
        label,
        "card.session.open"
            | "card.session.update"
            | "card.session.present"
            | "card.session.suspend"
            | "card.session.resume"
            | "card.session.dispose"
    )
}

/// Every effect the active source received, with its secret-free body, except
/// the card runtime's keep-alive calls (see [`is_card_lifecycle`]) and the
/// identity reads (see [`is_identity_read`]).
pub fn bodies(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<(String, JsonValue)> {
    cx.update(|cx| {
        shell
            .read(cx)
            .store()
            .read(cx)
            .session()
            .map(|s| {
                s.effects()
                    .filter(|(l, _)| {
                        !is_card_lifecycle(l) && !is_identity_read(l) && !is_mls_read(l)
                    })
                    .map(|(l, b)| (l.to_owned(), b.clone()))
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// The body of the last effect with `method`.
pub fn last_body(cx: &mut TestAppContext, shell: &Entity<Shell>, method: &str) -> JsonValue {
    bodies(cx, shell)
        .into_iter()
        .rev()
        .find(|(label, _)| label == method)
        .map(|(_, body)| body)
        .unwrap_or_else(|| panic!("no {method} effect"))
}

/// Whether the confirm strip is open.
pub fn strip_open(cx: &mut TestAppContext, shell: &Entity<Shell>) -> bool {
    cx.update(|cx| shell.read(cx).root().read(cx).confirm_strip().read(cx).is_open())
}

/// Ids of the rows of the shown conversation.
pub fn rows(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<String> {
    let workspace = workspace(cx, shell);
    cx.update(|cx| {
        workspace
            .read(cx)
            .conversation()
            .read(cx)
            .row_ids()
            .into_iter()
            .map(|id| id.to_string())
            .collect()
    })
}

/// Shows a context through the workspace navigation API.
pub fn show_context(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    shell: &Entity<Shell>,
    id: &str,
) {
    let workspace = workspace(cx, shell);
    let id = ramflux_desktop_core::ContextId::new(id);
    cx.update_window(handle.into(), |_, window, cx| {
        workspace.update(cx, |w, cx| w.select_context(Some(id), window, cx));
    })
    .expect("window");
    cx.run_until_parked();
}

/// Whether an element with `id` inside the element `scope` was painted.
pub fn exists_in(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    scope: &str,
    id: &str,
) -> bool {
    let (scope, id) = (scope.to_owned(), id.to_owned());
    in_window(cx, handle, move |window, _| window.within(scope).try_find(id).is_some())
}

/// Locks the active account with `account.lock` (as `rf account lock` or a
/// restart does). Settings no longer offers a session lock beside the app
/// lock, so the tests that cover a locked account start it here.
pub fn lock_active_account(
    cx: &mut TestAppContext,
    handle: WindowHandle<Root>,
    shell: &Entity<Shell>,
) {
    let root = cx.update(|cx| shell.read(cx).root().clone());
    let store = store_handle(cx, shell);
    in_window(cx, handle, move |window, cx| {
        let account_id = store.read(cx).active_account().cloned().expect("test: an active account");
        root.update(cx, |root, cx| {
            root.submit(
                ramflux_desktop_core::Intent::human(
                    ramflux_desktop_core::IntentKind::LockAccount { account_id },
                ),
                window,
                cx,
            )
        });
    });
}
