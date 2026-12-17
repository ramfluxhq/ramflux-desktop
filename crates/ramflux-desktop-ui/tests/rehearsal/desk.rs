// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! One desktop: the production window root on its own daemon, driven
//! through its painted controls (click, type, confirm) and read back through
//! its store. Every helper returns an error instead of panicking, so a
//! failed step is recorded and the rehearsal goes on.

use std::path::Path;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, Entity, MouseButton, Point, WindowBounds, WindowHandle, WindowOptions,
    px, size,
};
use ramflux_desktop_core::{ContextId, MomentId, Store};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::route::Page;
use ramflux_desktop_ui::shell::ShellOptions;

use super::host::Host;

/// Texts longer than this are pasted instead of typed.
const PASTE_FROM: usize = 256;

/// Whether an element `id` was painted inside the identity scope `scope`
/// (`within` requires its scope to exist).
fn in_scope(window: &gpui_kit::Window, scope: &str, id: &str) -> bool {
    let scope = gpui_kit::ElementId::Name(scope.to_owned().into());
    window.find_all(id.to_owned()).iter().any(|e| e.path().contains(&scope))
}

/// One desktop window.
pub struct Desk {
    /// Who this desktop belongs to in the rehearsal ("a", "b").
    pub tag: &'static str,
    handle: WindowHandle<Root>,
    shell: Entity<Shell>,
}

impl Desk {
    /// Opens the production window root set up by `options`, offscreen.
    pub fn open(host: &mut impl Host, tag: &'static str, options: ShellOptions) -> Self {
        let (handle, shell) = host.app(|cx| {
            let bounds = Bounds { origin: Point::default(), size: size(px(1280.), px(860.)) };
            let (window, shell) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| Shell::with_options(options, window, cx)),
            )
            .expect("offscreen window");
            (window.downcast::<Root>().expect("Root"), shell)
        });
        host.advance(10);
        Self { tag, handle, shell }
    }

    /// Closes the window, as quitting the desktop does: the window root, its
    /// store and its source are dropped (the source saves its stream cursor
    /// as it goes).
    pub fn close(self, host: &mut impl Host) -> Result<(), String> {
        let Self { handle, shell, .. } = self;
        drop(shell);
        host.window(handle.into(), |window, _| window.remove_window())?;
        host.advance(100);
        Ok(())
    }

    /// Installs the audio this desktop's calls use.
    pub fn set_call_audio(
        &self,
        host: &mut impl Host,
        audio: std::rc::Rc<dyn ramflux_desktop_ui::app::CallAudio>,
    ) {
        host.app(|cx| {
            let store = self.shell.read(cx).store().clone();
            store.update(cx, |store, _| store.set_call_audio(audio));
        });
    }

    /// Makes this window the active one (the 24 words are drawn only in an
    /// active window).
    pub fn activate(&self, host: &mut impl Host) -> Result<(), String> {
        host.window(self.handle.into(), |window, _| window.activate_window())
    }

    /// Reads this desktop's active store.
    pub fn store<R>(&self, host: &mut impl Host, f: impl FnOnce(&Store) -> R) -> R {
        host.app(|cx| f(self.shell.read(cx).store().read(cx).store()))
    }

    /// Reads the store the entry page's ceremonies live in: the daemon's own
    /// (the active store is the opened account's once there is one).
    pub fn entry_store<R>(&self, host: &mut impl Host, f: impl FnOnce(&Store) -> R) -> R {
        host.app(|cx| f(self.shell.read(cx).store().read(cx).entry_store()))
    }

    /// Reads the auto-generated local account code held in this desktop's
    /// test credential store, if any.
    pub fn stored_credential(&self, host: &mut impl Host, account: &str) -> Option<String> {
        let account = account.to_owned();
        host.app(|cx| {
            let handle = self.shell.read(cx).store().read(cx);
            let scope = handle.credential_scope();
            handle
                .credentials()
                .load(&scope, &account)
                .ok()
                .flatten()
                .map(|secret| secret.expose().to_owned())
        })
    }

    /// The page shown.
    pub fn page(&self, host: &mut impl Host) -> Page {
        host.app(|cx| self.shell.read(cx).page())
    }

    /// Whether an element with `id` was painted.
    pub fn exists(&self, host: &mut impl Host, id: &str) -> bool {
        let id = id.to_owned();
        host.window(self.handle.into(), move |window, _| window.try_find(id).is_some())
            .unwrap_or(false)
    }

    /// Whether an element with `id` inside the element `scope` was painted.
    pub fn exists_in(&self, host: &mut impl Host, scope: &str, id: &str) -> bool {
        let (scope, id) = (scope.to_owned(), id.to_owned());
        host.window(self.handle.into(), move |window, _| {
            in_scope(window, &scope, &id) && window.within(scope).try_find(id).is_some()
        })
        .unwrap_or(false)
    }

    /// The accessible label of the element `id`, if painted.
    pub fn label(&self, host: &mut impl Host, id: &str) -> Option<String> {
        let id = id.to_owned();
        host.window(self.handle.into(), move |window, _| {
            window.try_find(id).and_then(|e| e.label().map(str::to_owned))
        })
        .ok()
        .flatten()
    }

    /// The accessible label of the element `id` inside the element `scope`.
    pub fn label_in(&self, host: &mut impl Host, scope: &str, id: &str) -> Option<String> {
        let (scope, id) = (scope.to_owned(), id.to_owned());
        host.window(self.handle.into(), move |window, _| {
            if !in_scope(window, &scope, &id) {
                return None;
            }
            window.within(scope).try_find(id).and_then(|e| e.label().map(str::to_owned))
        })
        .ok()
        .flatten()
    }

    /// Clicks the element `id` (inside the element `scope`, when given).
    pub fn click(&self, host: &mut impl Host, scope: Option<&str>, id: &str) -> Result<(), String> {
        self.scroll_into_view(host, scope, id)?;
        let (scope, id) = (scope.map(str::to_owned), id.to_owned());
        let found = host.window(self.handle.into(), move |window, cx| {
            let present = match &scope {
                Some(scope) => {
                    in_scope(window, scope, &id)
                        && window.within(scope.clone()).try_find(id.clone()).is_some()
                }
                None => window.try_find(id.clone()).is_some(),
            };
            if present {
                match scope {
                    Some(scope) => window.within(scope).click(id, cx),
                    None => window.click(id, cx),
                }
            }
            present
        })?;
        if found { Ok(()) } else { Err(format!("desktop {}: no control to click", self.tag)) }
    }

    /// Scrolls the nearest visible container of `id` until `id` is drawn
    /// whole inside the window, as a person scrolls to a button below the
    /// fold (a real node's card is taller than the window). A control with
    /// only its top edge in the window counts as visible to the test window,
    /// but the click goes to its centre, below the window's edge (on Linux
    /// the window's own title bar and border push the page down that far).
    fn scroll_into_view(
        &self,
        host: &mut impl Host,
        scope: Option<&str>,
        id: &str,
    ) -> Result<(), String> {
        for _ in 0..20 {
            let (scope, id) = (scope.map(str::to_owned), id.to_owned());
            let hidden = host.window(self.handle.into(), move |window, cx| {
                let target = match &scope {
                    Some(scope) => {
                        if !in_scope(window, scope, &id) {
                            return None;
                        }
                        window.within(scope.clone()).try_find(id.clone())
                    }
                    None => window.try_find(id.clone()),
                };
                let viewport = window.viewport_size();
                let target =
                    target.filter(|t| !t.visible() || !drawn_whole(t.bounds(), viewport))?;
                // The scroll goes to the container's centre: it must be in the window.
                let container = target.path().iter().rev().skip(1).find(|ancestor| {
                    matches!(ancestor, gpui_kit::ElementId::Name(_))
                        && window.try_find((*ancestor).clone()).is_some_and(|a| {
                            a.visible() && drawn_whole(centre(a.bounds()), viewport)
                        })
                })?;
                let delta = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                    gpui_kit::px(0.),
                    gpui_kit::px(-300.),
                ));
                window.scroll(container.clone(), delta, cx);
                Some(())
            })?;
            if hidden.is_none() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Scrolls the shown conversation until `moment` is drawn, as a reader
    /// scrolls back to a message before opening its menu.
    pub fn scroll_to_moment(&self, host: &mut impl Host, moment: &MomentId) -> Result<(), String> {
        let field = host.app(|cx| self.shell.read(cx).workspace().read(cx).conversation().clone());
        let moment = moment.clone();
        host.window(self.handle.into(), move |_, cx| {
            field.update(cx, |conversation, cx| conversation.focus_moment(&moment, cx));
        })?;
        Ok(())
    }

    /// Scrolls the shown conversation to its newest message, as a reader
    /// taps "jump to latest".
    pub fn scroll_conversation_to_end(&self, host: &mut impl Host) -> Result<(), String> {
        let field = host.app(|cx| self.shell.read(cx).workspace().read(cx).conversation().clone());
        host.window(self.handle.into(), move |_, cx| {
            let scroller = field.read(cx).scroller().clone();
            scroller.update(cx, |state, cx| state.scroll_to_end(cx));
        })?;
        Ok(())
    }

    /// Scrolls the shown conversation to its oldest loaded message, as a
    /// reader dragging the scrollbar to the top.
    pub fn scroll_conversation_to_top(&self, host: &mut impl Host) -> Result<(), String> {
        let field = host.app(|cx| self.shell.read(cx).workspace().read(cx).conversation().clone());
        host.window(self.handle.into(), move |_, cx| {
            let scroller = field.read(cx).scroller().clone();
            scroller.update(cx, |state, cx| {
                let _ = state.scroll_to_item(0, cx);
            });
        })?;
        Ok(())
    }

    /// Clicks the painted element labeled `label` (a menu item).
    pub fn click_label(&self, host: &mut impl Host, label: &str) -> Result<(), String> {
        let label = label.to_owned();
        let found = host.window(self.handle.into(), move |window, cx| {
            let found = window.find_all_by_label(&label);
            let at = found.first()?.bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
            Some(())
        })?;
        found.ok_or_else(|| format!("desktop {}: nothing labeled to click", self.tag))
    }

    /// Focuses the input `id` and types `text`; a long text (a contact
    /// card) is pasted, as a person does: one paste from the clipboard, not
    /// thousands of keystrokes each followed by a frame (typing a 4 KB card
    /// that way took about a minute of the rehearsal's own time).
    pub fn type_into(&self, host: &mut impl Host, id: &str, text: &str) -> Result<(), String> {
        let (id, text) = (id.to_owned(), text.to_owned());
        let found = host.window(self.handle.into(), move |window, cx| {
            if window.try_find(id.clone()).is_none() {
                return false;
            }
            window.click(id, cx);
            if text.len() > PASTE_FROM {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                let paste = if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" };
                if let Ok(key) = gpui_kit::Keystroke::parse(paste) {
                    window.dispatch_keystroke(key, cx);
                }
                window.render_frame(cx);
            } else {
                window.input(&text, cx);
            }
            true
        })?;
        if found { Ok(()) } else { Err(format!("desktop {}: no input to type into", self.tag)) }
    }

    /// Replaces the composer's text with `text`, as a person selecting all
    /// of it and typing anew (an edit starts from the message's text).
    pub fn replace_composer_text(&self, host: &mut impl Host, text: &str) -> Result<(), String> {
        let input = host
            .app(|cx| self.shell.read(cx).workspace().read(cx).composer().read(cx).input().clone());
        let text = text.to_owned();
        host.window(self.handle.into(), move |window, cx| {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        })
    }

    /// Whether the confirm strip is open (it is never a modal).
    pub fn strip_open(&self, host: &mut impl Host) -> bool {
        host.app(|cx| self.shell.read(cx).root().read(cx).confirm_strip().read(cx).is_open())
    }

    /// Clicks the Confirm button of the open confirm strip once.
    pub fn tap_confirm(&self, host: &mut impl Host) -> Result<(), String> {
        let center = host.window(self.handle.into(), |window, cx| {
            let center = window.try_find("confirm-accept")?.bounds().center();
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
            Some(center)
        })?;
        center.map(|_| ()).ok_or_else(|| format!("desktop {}: no Confirm button", self.tag))
    }

    /// Shows a conversation through the workspace navigation.
    pub fn show_context(&self, host: &mut impl Host, id: &ContextId) -> Result<(), String> {
        // A conversation is shown in the Messages section, as a person
        // chooses it from there.
        let _ = self.click(host, None, "nav-messages");
        let workspace = host.app(|cx| self.shell.read(cx).workspace().clone());
        let id = id.clone();
        host.window(self.handle.into(), move |window, cx| {
            workspace.update(cx, |w, cx| w.select_context(Some(id), window, cx));
        })
    }

    /// The conversation the workspace shows.
    pub fn current_context(&self, host: &mut impl Host) -> Option<ContextId> {
        host.app(|cx| self.shell.read(cx).workspace().read(cx).current_context().cloned())
    }

    /// Whether a new-conversation draft is open.
    pub fn draft_open(&self, host: &mut impl Host) -> bool {
        host.app(|cx| {
            self.shell.read(cx).workspace().read(cx).new_conversation().read(cx).is_open()
        })
    }

    /// Clicks the composer's attach button and answers the native file
    /// dialog it opened with `path`. Where the context cannot answer a
    /// dialog (offscreen), the chosen path is handed to the composer the way
    /// the dialog would. Returns how the file was chosen.
    pub fn attach_file(&self, host: &mut impl Host, path: &Path) -> Result<&'static str, String> {
        self.click(host, None, "composer-attach")?;
        if host.answer_file_prompt(path) {
            return Ok("file dialog answered");
        }
        let composer = host.app(|cx| self.shell.read(cx).workspace().read(cx).composer().clone());
        let chosen = path.display().to_string();
        host.window(self.handle.into(), move |window, cx| {
            composer.update(cx, |c, cx| c.attach_chosen(&chosen, window, cx));
        })?;
        Ok("dialog result handed to the composer (offscreen: no dialog to answer)")
    }

    /// Locks the active account with `account.lock`, as `rf account lock`
    /// or a restart does (Settings offers only the app lock's Lock now).
    pub fn lock_account(&self, host: &mut impl Host) -> Result<(), String> {
        let (root, store) = host
            .app(|cx| (self.shell.read(cx).root().clone(), self.shell.read(cx).store().clone()));
        let tag = self.tag;
        host.window(self.handle.into(), move |window, cx| {
            let Some(account_id) = store.read(cx).active_account().cloned() else {
                return Err(format!("desktop {tag}: no active account to lock"));
            };
            root.update(cx, |root, cx| {
                root.submit(
                    ramflux_desktop_core::Intent::human(
                        ramflux_desktop_core::IntentKind::LockAccount { account_id },
                    ),
                    window,
                    cx,
                )
            });
            Ok(())
        })?
    }

    /// Opens Settings at `section`.
    pub fn open_settings(
        &self,
        host: &mut impl Host,
        section: ramflux_desktop_ui::settings::SettingsSection,
    ) {
        host.app(|cx| self.shell.update(cx, |shell, cx| shell.open_settings_at(section, cx)));
        host.advance(10);
    }

    /// Closes Settings when open.
    pub fn close_settings(&self, host: &mut impl Host) {
        host.app(|cx| {
            self.shell.update(cx, |shell, cx| {
                if shell.is_settings_open() {
                    shell.close_settings_now(cx);
                }
            });
        });
        host.advance(10);
    }

    /// Ticks until `done` holds or `limit` passes.
    pub fn until<H: Host>(
        &self,
        host: &mut H,
        limit: Duration,
        what: &str,
        mut done: impl FnMut(&Self, &mut H) -> bool,
    ) -> Result<Duration, String> {
        let start = Instant::now();
        while !done(self, host) {
            if start.elapsed() > limit {
                return Err(format!(
                    "desktop {}: timed out after {limit:?} waiting for {what}",
                    self.tag
                ));
            }
            host.tick();
        }
        Ok(start.elapsed())
    }

    /// Saves light and dark renders as `<name>_<tag>_<mode>.png` in `dir`
    /// with the developer panel closed. Returns how many files were written
    /// (none on a context without a renderer).
    pub fn shots(&self, host: &mut impl Host, dir: &Path, name: &str) -> Result<usize, String> {
        if host.app(|cx| self.shell.read(cx).is_dev_panel_visible()) {
            return Err("screenshots are taken with the developer panel closed".to_owned());
        }
        let mut written = 0;
        for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            host.app(|cx| {
                Theme::change(mode, None, cx);
                cx.refresh_windows();
            });
            host.window(self.handle.into(), |_, _| {})?;
            let path = dir.join(format!("{name}_{}_{suffix}.png", self.tag));
            if host.screenshot(self.handle.into(), &path)? {
                written += 1;
            }
        }
        host.app(|cx| {
            Theme::change(ThemeMode::Light, None, cx);
            cx.refresh_windows();
        });
        host.advance(10);
        Ok(written)
    }
}

/// Whether `bounds` lie wholly inside a window of size `viewport`.
fn drawn_whole(
    bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
) -> bool {
    let zero = gpui_kit::px(0.);
    bounds.origin.x >= zero
        && bounds.origin.y >= zero
        && bounds.origin.x + bounds.size.width <= viewport.width
        && bounds.origin.y + bounds.size.height <= viewport.height
}

/// The centre of `bounds`, as an empty rectangle (where a scroll or click lands).
fn centre(bounds: gpui_kit::Bounds<gpui_kit::Pixels>) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    gpui_kit::Bounds { origin: bounds.center(), size: gpui_kit::Size::default() }
}
