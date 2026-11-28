// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The account step: unlock an existing account (six-digit account code),
//! or create an account with its recovery phrase, or restore a backup on a
//! confirmed node.
//!
//! Each form hands its secret to the intent root as a `SecretInput` and
//! clears the masked input at once.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, IntoElement, SharedString, Window, div};
use ramflux_desktop_core::{
    Account, AccountId, AccountKind, BackupPhase, IntentKind, LockState, Networking, NodeId,
    SecretInput, Store, methods,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary, text_subheading};

use super::remove::LockNotice;
use super::{AccountPath, EntryPage};
use crate::i18n::{tr, tr_args};
use crate::ids::domain_id;

/// Takes the value of a masked input as a one-shot secret and clears it.
fn take_secret(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> SecretInput {
    let secret = SecretInput::new(input.read(cx).value().to_string());
    input.update(cx, |input, cx| input.set_value("", window, cx));
    secret
}

/// The name `account` is shown by: its display name, else "Account". A label
/// the daemon did not report stands in as the account's own id; that is no
/// name, so it is never shown.
pub(crate) fn display_name(account: Option<&Account>) -> SharedString {
    account
        .map(|a| a.label.trim())
        .filter(|label| {
            !label.is_empty()
                && account.is_none_or(|a| *label != a.id.as_str())
                && !is_ceremony_id(label)
        })
        .map_or_else(|| tr("entry.account.fallback"), |label| SharedString::from(label.to_owned()))
}

/// Whether `label` has the shape of a core account id: `account-` and 43
/// base64url characters (a 32-byte value without padding). A real name that
/// merely starts with `account-` ("account-team") is a name.
fn is_ceremony_id(label: &str) -> bool {
    label.strip_prefix("account-").is_some_and(|rest| {
        rest.len() == 43
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// The account a lock page binds to (lead decisions 10.5 and 10.12, D-6).
///
/// - While an app lock is engaged on an open account
///   ([`Store::app_lock_engaged`]), the page binds to that account and to no
///   other: a pick made earlier and every session-locked account are
///   ignored, so a code typed for the app lock is never sent for another
///   account. With several engaged accounts it binds to the one the window
///   presented last (`presented`), else to the first engaged one by id. An
///   engaged lock on an AI participant alone binds the page to nothing.
/// - Otherwise the account the user picked, while it is held; else the one
///   the window presented last, while it is held; else the first held one.
///
/// AI participants are started by the agent host and never unlocked here.
pub(crate) fn bound_account(
    store: &Store,
    choice: Option<&AccountId>,
    presented: Option<&AccountId>,
) -> Option<AccountId> {
    let person =
        |id: &AccountId| store.account(id).is_some_and(|a| a.kind != AccountKind::HeadlessAi);
    if store.accounts().any(|a| store.app_lock_engaged(&a.id)) {
        let engaged = |id: &&AccountId| person(id) && store.app_lock_engaged(id);
        return presented
            .filter(engaged)
            .or_else(|| store.accounts().map(|a| &a.id).find(engaged))
            .cloned();
    }
    let held = |id: &&AccountId| {
        person(id)
            && store
                .account(id)
                .is_some_and(|a| a.lock_state == LockState::Locked || store.app_locked(id))
    };
    choice
        .filter(held)
        .or_else(|| presented.filter(held))
        .cloned()
        .or_else(|| EntryPage::locked_account(store).map(|a| a.id.clone()))
}

impl EntryPage {
    /// The account the lock or unlock form unlocks (see [`bound_account`]).
    pub(super) fn unlock_target(&self, cx: &App) -> Option<AccountId> {
        let handle = self.store.read(cx);
        bound_account(handle.entry_store(), self.lock_choice.as_ref(), handle.remembered_account())
    }

    /// The people's accounts held closed (locked, or behind their app lock).
    fn held_people(&self, cx: &App) -> usize {
        let store = self.store.read(cx).entry_store();
        store
            .accounts()
            .filter(|a| {
                (a.lock_state == LockState::Locked || store.app_locked(&a.id))
                    && a.kind != AccountKind::HeadlessAi
            })
            .count()
    }

    /// Whether an app lock is engaged on an open account: its lock page
    /// stays bound to that account (no picker, no other account's paths
    /// behind it). A session-locked account with its app lock on does not
    /// count: it is met from the picker like any locked account (D-6).
    fn app_held(&self, cx: &App) -> bool {
        let store = self.store.read(cx).entry_store();
        store.accounts().any(|a| store.app_lock_engaged(&a.id))
    }

    /// Whether the account picker is reachable from the lock page: more than
    /// one held account, and no app lock holding one.
    fn picker_reachable(&self, cx: &App) -> bool {
        !self.app_held(cx) && self.held_people(cx) > 1
    }

    /// Whether the lock page shows the account picker instead of one
    /// account's lock form: several accounts are held and the user has not
    /// picked one yet.
    pub fn shows_picker(&self, cx: &App) -> bool {
        self.picker_reachable(cx)
            && self.lock_choice.as_ref().is_none_or(|id| {
                let store = self.store.read(cx).entry_store();
                store.account(id).is_none_or(|a| a.lock_state == LockState::Unlocked)
            })
    }

    /// Whether the user asked to add another account (create or restore)
    /// from the picker: the shell shows the account step's paths then.
    pub fn adds_account(&self) -> bool {
        self.adding_account
    }

    /// The user picked `account` on the picker: its lock page opens.
    fn choose_account(&mut self, account: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        self.lock_notice = None;
        self.removed_notice = None;
        self.adding_account = false;
        self.lock_choice = Some(account);
        self.sync_lock_mark(cx);
        cx.notify();
    }

    /// "Back to accounts" on the lock page: the picker shows again.
    fn back_to_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        self.close_remove(cx);
        self.lock_notice = None;
        self.adding_account = false;
        self.lock_choice = None;
        cx.notify();
    }

    /// "Add another account" on the picker: the create and restore paths.
    fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        self.lock_choice = None;
        self.adding_account = true;
        cx.notify();
    }

    /// Forgets the picker's choice and the add-account request once an
    /// account is open: the next lock starts at the picker again.
    pub(super) fn sync_picker(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx).entry_store();
        if store.accounts().any(|a| a.lock_state == LockState::Unlocked && !store.app_locked(&a.id))
            && (self.lock_choice.is_some() || self.adding_account)
            && !self.holds_ceremony(cx)
        {
            self.lock_choice = None;
            self.adding_account = false;
            cx.notify();
        }
    }

    /// The name an account is shown by: its display name, else "Account".
    /// Never its id.
    pub(super) fn account_name(&self, id: &AccountId, cx: &App) -> SharedString {
        let handle = self.store.read(cx);
        display_name(handle.entry_store().account(id).or_else(|| handle.store().account(id)))
    }

    fn locked_account(store: &Store) -> Option<&Account> {
        store.accounts().find(|a| {
            (a.lock_state == LockState::Locked || store.app_locked(&a.id))
                && a.kind != AccountKind::HeadlessAi
        })
    }

    /// The node new accounts bind to: the chosen one, else the default,
    /// else the first confirmed and enabled node.
    fn target_node(&self, store: &Store) -> Option<NodeId> {
        let usable = |id: &NodeId| store.node(id).is_some_and(|n| n.confirmed && n.enabled);
        self.node
            .clone()
            .filter(usable)
            .or_else(|| {
                store
                    .nodes()
                    .find(|n| n.is_default && n.confirmed && n.enabled)
                    .map(|n| n.id.clone())
            })
            .or_else(|| store.nodes().find(|n| n.confirmed && n.enabled).map(|n| n.id.clone()))
    }

    fn submit_secret(&mut self, kind: IntentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.root.update(cx, |root, cx| root.submit_secret(kind, window, cx));
        cx.notify();
    }

    /// Sends the typed passphrase for the locked account and clears the input.
    pub fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account = self.unlock_target(cx);
        let secret = take_secret(&self.inputs.passphrase, window, cx);
        // Return does nothing while the daemon holds a wait or exhaustion.
        if account.as_ref().is_some_and(|id| self.code_held(id, cx)) {
            return;
        }
        let Some(account_id) = account.filter(|_| !secret.is_empty()) else { return };
        self.lock_notice = None;
        self.removed_notice = None;
        self.submitted = Some(account_id.clone());
        self.submit_secret(IntentKind::Unlock { account_id, secret }, window, cx);
    }

    /// Whether the daemon's wait after wrong codes runs, or the attempts are
    /// used up, for `account`: no code is sent then.
    fn code_held(&self, account: &AccountId, cx: &App) -> bool {
        let handle = self.store.read(cx);
        handle.entry_store().app_lock(account).is_some_and(|lock| {
            lock.code_attempts_exhausted
                || lock.code_retry_after_ms.is_some_and(|ms| {
                    crate::settings::account::remaining_ms(&self.code_clock, ms) > 0
                })
        })
    }

    /// The user asked to recover `account` with its recovery phrase: the
    /// recovery screens open (nothing is sent yet).
    fn open_recovery(&mut self, account: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        self.lock_notice = None;
        self.removed_notice = None;
        self.recovery.update(cx, |panel, cx| panel.open(account, window, cx));
        self.recovery_open = true;
        cx.notify();
    }

    pub(super) fn render_account_step(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let _ = window;
        let store = self.store.read(cx).store().clone();
        let accounts: Vec<Account> = store.accounts().cloned().collect();
        let awaiting = self.awaits_restore_listing(cx);
        let body = if awaiting {
            // The session that took over is empty until its first jobs
            // listing: the restore result as last seen (or a plain line)
            // stays, never an earlier step or an unlock form.
            let held = self.full_restore.read(cx).held_job(cx).is_some();
            v_flex()
                .id("entry-restore-finishing")
                .test_support()
                .gap(space(3.))
                .children(held.then(|| self.full_restore.clone()))
                .child(
                    h_flex()
                        .id("entry-restore-finishing-line")
                        .gap(space(2.))
                        .items_center()
                        .text_size(text_secondary())
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child(tr("entry.restore.finishing")),
                )
                .into_any_element()
        } else if self.recovery_open {
            // The recovery takes the place of the forms; every way out
            // (cancel, done, close) comes back to them.
            self.recovery.clone().into_any_element()
        } else if self.ceremony_open
            && (accounts.is_empty() || self.adding_account || self.holds_ceremony(cx))
        {
            // The ceremony takes the place of the forms; every way out
            // (cancel, done, close) comes back to them.
            self.ceremony.clone().into_any_element()
        } else if self.awaits_session(cx) {
            self.render_session_wait(cx).into_any_element()
        } else if accounts.is_empty() {
            self.render_paths(&store, cx).into_any_element()
        } else if self.adding_account {
            // Another account next to the held ones: the same paths, with
            // the way back to the picker.
            v_flex()
                .gap(space(3.))
                .child(
                    h_flex().child(
                        Button::new("account-add-back")
                            .design_text(cx)
                            .design_label(tr("entry.lock.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.back_to_accounts(window, cx);
                            })),
                    ),
                )
                .child(self.render_paths(&store, cx))
                .into_any_element()
        } else {
            // A full restore that just finished (the account it installed
            // is listed now) stays in view until closed: above the unlock
            // when the account is locked; with "Open account" when the
            // daemon reopened it already (the shell holds this page).
            let shown = self.full_restore.read(cx).followed_job(cx);
            let open = shown.as_ref().filter(|job| {
                job.phase == BackupPhase::Done
                    && accounts.iter().any(|a| a.lock_state == LockState::Unlocked)
            });
            let open_account = open.map(|job| {
                let id = job.id.clone();
                h_flex().child(
                    Button::new("entry-open-account")
                        .design_primary(cx)
                        .design_label(tr("entry.restore.open_account"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let id = id.clone();
                            this.full_restore.update(cx, |panel, cx| panel.dismiss(id, cx));
                        })),
                )
            });
            v_flex()
                .gap(space(4.))
                .children(shown.is_some().then(|| self.full_restore.clone()))
                .children(open_account)
                .child(self.render_picker(&accounts, cx))
                .into_any_element()
        };
        let removed = self.removed_notice.as_ref().map(|name| {
            div()
                .id("entry-removed")
                .role(gpui_kit::Role::Status)
                .text_size(text_caption())
                .text_color(cx.theme().success)
                .child(tr_args("entry.remove.done", &[("name", name)]))
        });
        v_flex().id("entry-account").gap(space(3.)).children(removed).child(body)
    }

    /// A freshly opened account session that has not answered: a neutral
    /// loading line, and once the bound passed (or a read failed) the
    /// error with the ways out.
    fn render_session_wait(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.session_failed(cx) {
            return h_flex()
                .id("entry-session-loading")
                .test_support()
                .gap(space(2.))
                .items_center()
                .text_size(text_secondary())
                .text_color(cx.theme().muted_foreground)
                .child(Spinner::new().small())
                .child(tr("entry.account.loading"))
                .into_any_element();
        }
        let account = self.store.read(cx).active_account().cloned();
        // Named by the name the daemon keeps for it ("Account" when none is
        // known yet, never its id): the account's own session has not
        // answered, so the daemon's own listing is read too.
        let name = account.as_ref().map_or_else(String::new, |id| {
            let handle = self.store.read(cx);
            let listed = handle
                .daemon_store()
                .into_iter()
                .chain(std::iter::once(handle.store()))
                .find_map(|store| store.account(id));
            display_name(listed).to_string()
        });
        v_flex()
            .id("entry-session-failed")
            .test_support()
            .gap(space(3.))
            .child({
                let text = tr_args("entry.account.load_failed", &[("name", &name)]);
                div()
                    .id("entry-session-failed-text")
                    // A div with no role is not in the accessibility tree, and the
                    // alert's own text is not exposed: this node carries the message.
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .child(Alert::error("entry-session-failed-alert", text))
            })
            .child(
                h_flex().gap(space(2.)).child(
                    Button::new("entry-session-retry")
                        .design_primary(cx)
                        .design_label(tr("entry.account.retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.retry_session(cx))),
                ),
            )
            .into_any_element()
    }

    /// The account picker: one row per account (avatar, name, the short id
    /// line and its state at the end). A person's held row opens that
    /// account's lock page; there is no code field and no unlock button here.
    /// "Add another account" leads to the create and restore paths.
    pub(super) fn render_picker(
        &self,
        accounts: &[Account],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let app_closed: Vec<AccountId> = {
            let store = self.store.read(cx).entry_store();
            store
                .accounts()
                .filter(|a| store.app_lock_engaged(&a.id))
                .map(|a| a.id.clone())
                .collect()
        };
        let muted = cx.theme().muted_foreground;
        let palette = ramflux_desktop_navigation::palette(cx);
        let rows: Vec<AnyElement> = accounts
            .iter()
            .map(|account| {
                let name = display_name(Some(account));
                let held = account.kind != AccountKind::HeadlessAi
                    && (account.lock_state == LockState::Locked
                        || app_closed.contains(&account.id));
                let detail = SharedString::from(super::parts::short_id(account.id.as_str()));
                let kind = if account.kind == AccountKind::HeadlessAi {
                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Agent
                } else {
                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Person
                };
                let state = tr(match account.lock_state {
                    _ if app_closed.contains(&account.id) => "entry.app_lock.locked",
                    LockState::Locked => "entry.account.locked",
                    LockState::Unlocked => "entry.account.unlocked",
                });
                let content = h_flex()
                    .w_full()
                    .gap(space(3.))
                    .items_center()
                    .child(crate::avatar::avatar(
                        ramflux_desktop_navigation::row::initial(&name),
                        kind,
                        palette,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .child(
                                div()
                                    .text_size(text_secondary())
                                    .font_semibold()
                                    .child(name.clone()),
                            )
                            .child(div().text_size(text_caption()).text_color(muted).child(detail))
                            .children((account.kind == AccountKind::HeadlessAi).then(|| {
                                div()
                                    .id(domain_id("account-agent", &account.id))
                                    .role(gpui_kit::Role::Status)
                                    .aria_label(tr("agent.entry.not_unlocked"))
                                    .test_support()
                                    .text_size(text_caption())
                                    .text_color(muted)
                                    .child(tr("agent.entry.not_unlocked"))
                            })),
                    )
                    .children((account.networking == Networking::Pending).then(|| {
                        div()
                            .id(domain_id("account-networking", &account.id))
                            .role(gpui_kit::Role::Status)
                            .aria_label(tr("networking.pending_text"))
                            .test_support()
                            .child(Tag::warning().small().child(tr("networking.pending")))
                    }))
                    .child(div().text_size(text_caption()).text_color(muted).child(state.clone()));
                if held {
                    let id = account.id.clone();
                    Button::new(domain_id("account", &account.id))
                        .design_secondary(cx)
                        .w_full()
                        .h(ramflux_desktop_navigation::scale::design_px(64.0))
                        .accessibility_label(SharedString::from(format!("{name}, {state}")))
                        .child(content)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_account(id.clone(), window, cx);
                        }))
                        .into_any_element()
                } else {
                    div()
                        .id(domain_id("account", &account.id))
                        .w_full()
                        .px(space(3.))
                        .py(space(2.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .rounded(cx.theme().radius)
                        .child(content)
                        .into_any_element()
                }
            })
            .collect();
        v_flex()
            .id("account-picker")
            .test_support()
            .w_full()
            .gap(space(3.))
            .child(
                div()
                    .id("account-picker-title")
                    .role(gpui_kit::Role::Heading)
                    .text_size(text_secondary())
                    .font_semibold()
                    .child(tr("entry.accounts.title")),
            )
            .children(rows)
            .child(
                h_flex().child(
                    Button::new("account-add")
                        .design_secondary(cx)
                        .design_label(tr("entry.accounts.add"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_account(window, cx);
                        })),
                ),
            )
    }

    fn segment<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: &[(T, SharedString)],
        selected: T,
        set: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(id)
            .gap(space(1.))
            .children(options.iter().enumerate().map(|(ix, (value, label))| {
                let value = *value;
                Button::new(domain_id(id, &ix))
                    .small()
                    .design_secondary(cx)
                    .selected(value == selected)
                    .design_label(label.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, value);
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }

    fn render_paths(&self, store: &Store, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.target_node(store);
        let nodes: Vec<(NodeId, SharedString)> = store
            .nodes()
            .filter(|n| n.confirmed && n.enabled)
            .map(|n| (n.id.clone(), SharedString::from(n.id.to_string())))
            .collect();
        let node_buttons: Vec<Button> = nodes
            .into_iter()
            .map(|(id, label)| {
                let chosen = Some(&id) == target.as_ref();
                Button::new(domain_id("entry-node-choice", &id))
                    .small()
                    .design_secondary(cx)
                    .selected(chosen)
                    .design_label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.node = Some(id.clone());
                        cx.notify();
                    }))
            })
            .collect();
        let paths = [
            (AccountPath::Create, tr("entry.path.create")),
            (AccountPath::Restore, tr("entry.path.restore")),
        ];
        let form = match self.path {
            AccountPath::Create => self.render_phrase_entry(cx),
            AccountPath::Restore => self.render_restore(cx),
        };
        v_flex()
            .gap(space(3.))
            .child(self.segment("entry-path", &paths, self.path, |this, path| this.path = path, cx))
            .when(self.path != AccountPath::Restore, |col| {
                col.child(
                    v_flex()
                        .gap(space(1.))
                        .child(
                            div()
                                .text_size(text_caption())
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("entry.node.label")),
                        )
                        .child(
                            h_flex().flex_wrap().gap(space(1.)).children(node_buttons).child(
                                Button::new("entry-review-nodes")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(tr("entry.node.review"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.review_nodes = true;
                                        cx.notify();
                                    })),
                            ),
                        ),
                )
            })
            .child(form)
    }

    /// "Create account with recovery phrase": the only creation path.
    fn render_phrase_entry(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("account-create-phrase-entry")
            .test_support()
            .gap(space(3.))
            .child(
                div()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("ceremony.entry.help")),
            )
            .child(
                h_flex().child(
                    Button::new("account-create-phrase")
                        .design_primary(cx)
                        .design_label(tr("ceremony.entry.button"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let node = this.target_node(this.store.read(cx).store());
                            this.ceremony.update(cx, |panel, cx| {
                                panel.set_node(node, cx);
                                panel.open(window, cx);
                            });
                            this.ceremony_open = true;
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_restore(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap(space(3.))
            .child(
                div()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("entry.restore.full_help")),
            )
            .child(div().id("entry-full-restore").test_support().child(self.full_restore.clone()))
            .into_any_element()
    }
}

impl EntryPage {
    /// The lock view: the app name for the cover; for the lock page the
    /// bound account's initial and display name with "Locked" under it, the
    /// account code field and its unlock button. Nothing else of the accounts
    /// is shown. While the recovery of the locked account is open it takes the place of
    /// the code form; the cover never shows it.
    pub(super) fn render_lock(
        &self,
        cover: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = window;
        if !cover && self.recovery_open {
            return div()
                .id("entry-lock-recovery")
                .size_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(gpui_kit::rems(360.0 / 15.0))
                        .mx_auto()
                        .p(space(4.))
                        .child(self.recovery.clone()),
                )
                .into_any_element();
        }
        if !cover && self.shows_picker(cx) {
            // Several held accounts: the user picks one first, then its lock
            // page opens. Nothing but the picker is shown.
            let accounts: Vec<Account> =
                self.store.read(cx).entry_store().accounts().cloned().collect();
            let notice = self.removed_notice.as_ref().map(|name| {
                div()
                    .id("lock-removed")
                    .role(gpui_kit::Role::Status)
                    .text_size(text_caption())
                    .text_color(cx.theme().success)
                    .child(tr_args("entry.remove.done", &[("name", name)]))
            });
            return div()
                .id("entry-lock-frame")
                .size_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .id("entry-lock")
                        .min_h_full()
                        .items_center()
                        .justify_center()
                        .gap(space(3.))
                        .p(space(4.))
                        .children(notice)
                        .child(
                            v_flex()
                                .w_full()
                                .max_w(gpui_kit::rems(360.0 / 15.0))
                                .child(self.render_picker(&accounts, cx)),
                        ),
                )
                .into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let bound = if cover { None } else { self.unlock_target(cx) };
        let title = match &bound {
            Some(id) => {
                let name = self.account_name(id, cx);
                v_flex()
                    .id("lock-account")
                    .gap(space(2.))
                    .items_center()
                    .child(crate::avatar::avatar(
                        ramflux_desktop_navigation::row::initial(&name),
                        ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                        ramflux_desktop_navigation::palette(cx),
                    ))
                    .child(
                        div()
                            .id("lock-title")
                            // The bound account is announced as the page's heading.
                            .role(gpui_kit::Role::Heading)
                            .aria_label(name.clone())
                            .test_support()
                            .text_size(text_subheading())
                            .child(name),
                    )
                    .into_any_element()
            }
            None => div()
                .id("lock-title")
                .text_size(text_subheading())
                .child(tr("app.name"))
                .into_any_element(),
        };
        let mut column = v_flex()
            .w_full()
            .max_w(gpui_kit::rems(360.0 / 15.0))
            .gap(space(3.))
            .items_center()
            .child(title);
        if !cover {
            let unlocking = self.submitted.is_some();
            let nothing_to_unlock = self.unlock_target(cx).is_none();
            let target = self.unlock_target(cx);
            let handle = self.store.read(cx);
            let store = handle.entry_store();
            // Only a refusal of an unlock after this lock page began for this
            // account (and this closing of its lock) is named.
            let since = match (&self.lock_mark, target.as_ref()) {
                (Some((id, _, mark)), Some(target)) if id == target => *mark,
                _ => u64::MAX,
            };
            let last_refusal = store
                .failures_since(since)
                .iter()
                .rev()
                .find(|f| f.method == methods::ACCOUNT_UNLOCK)
                .map(|f| f.message.clone());
            // The typed refusal of the code, and the daemon's wait or exhaustion.
            let refusal =
                target.as_ref().and_then(|id| store.app_lock_refusal(id)).filter(|_| !unlocking);
            let wrong_code = refusal == Some(ramflux_desktop_core::AppLockCodeRefusal::Wrong);
            let lock_state = target.as_ref().and_then(|id| store.app_lock(id));
            // Exhaustion is the daemon's state, never a stale refusal.
            let exhausted = lock_state.is_some_and(|lock| lock.code_attempts_exhausted);
            let wait_ms = lock_state
                .and_then(|lock| lock.code_retry_after_ms)
                .map_or(0, |ms| crate::settings::account::remaining_ms(&self.code_clock, ms));
            let waiting = wait_ms > 0 && !exhausted;
            if waiting && !self.code_ticking.get() {
                // The countdown is drawn again each second.
                self.code_ticking.set(true);
                let ticking = self.code_ticking.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                        ticking.set(false);
                        cx.update(|window, _| window.refresh()).ok();
                    })
                    .detach();
            }
            let blocked = unlocking || waiting || exhausted;
            let refused_text = last_refusal.filter(|_| !unlocking);
            // One status line, never stacked: the wait, else the wrong code,
            // else a refusal the daemon did not type (the generic sentence).
            // The notice of a wrong code at the recovery belongs to the
            // exhausted page, above its title.
            let status: Option<(&'static str, SharedString)> = if waiting {
                // After a recovery phrase was accepted the same countdown says so.
                let (id, key) = if self.lock_notice == Some(LockNotice::PhraseAccepted) {
                    ("lock-phrase-accepted", "entry.app_lock.phrase_accepted_wait")
                } else {
                    ("lock-code-wait", "settings.app_lock.code_wait")
                };
                Some((id, tr_args(key, &[("time", &crate::settings::account::countdown(wait_ms))])))
            } else if wrong_code {
                Some(("lock-wrong-code", tr("entry.app_lock.wrong_code")))
            } else if refused_text.is_some() {
                Some(("lock-refused", tr("backend.failure.generic")))
            } else if self.lock_notice == Some(LockNotice::WrongCode) && !exhausted {
                Some(("lock-recovery-wrong-code", tr("recovery.ended.wrong_code")))
            } else {
                None
            };
            let status_line = status.map(|(id, text)| {
                div()
                    .id(id)
                    .role(gpui_kit::Role::Status)
                    .text_size(text_caption())
                    .text_color(cx.theme().danger)
                    .child(text)
            });
            if bound.is_some() && !exhausted {
                column = column
                    .child(
                        div()
                            .id("lock-help")
                            .text_size(text_caption())
                            .text_color(muted)
                            .child(tr("entry.app_lock.locked")),
                    )
                    .child(
                        div()
                            .id("lock-instruction")
                            .text_size(text_secondary())
                            .child(tr("entry.lock.instruction")),
                    );
            } else if !exhausted {
                column = column.child(
                    div()
                        .id("lock-help")
                        .text_size(text_caption())
                        .text_color(muted)
                        .child(tr("entry.app_lock.locked")),
                );
            }
            if exhausted && self.lock_notice == Some(LockNotice::WrongCode) {
                column = column.child(
                    div()
                        .id("lock-recovery-wrong-code")
                        .role(gpui_kit::Role::Status)
                        .text_size(text_caption())
                        .text_color(cx.theme().danger)
                        .child(tr("recovery.ended.wrong_code")),
                );
            }
            if exhausted {
                // No code field: the account is recovered with its recovery
                // phrase and account code, or removed from this device.
                let recover_target = target.clone();
                let remove_target = target.clone();
                column = column
                    .child(
                        div()
                            .id("lock-code-exhausted-title")
                            .role(gpui_kit::Role::Heading)
                            .text_size(text_secondary())
                            .font_semibold()
                            .child(tr("entry.app_lock.exhausted_title")),
                    )
                    .child(
                        div()
                            .id("lock-code-exhausted")
                            .role(gpui_kit::Role::Status)
                            .text_size(text_caption())
                            .text_color(cx.theme().danger)
                            .child(tr("entry.app_lock.exhausted_body")),
                    )
                    .children(recover_target.map(|account| {
                        Button::new("lock-restore")
                            .design_primary(cx)
                            .design_label(tr("entry.app_lock.recover"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_recovery(account.clone(), window, cx);
                            }))
                    }))
                    .children(remove_target.map(|account| {
                        Button::new("lock-remove")
                            .design_danger_quiet(cx)
                            .design_label(tr("entry.app_lock.remove"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_remove(account.clone(), window, cx);
                            }))
                    }));
            } else {
                column = column
                    .child(crate::secret_field::no_copy(
                        Input::new(&self.inputs.passphrase)
                            .id("passphrase")
                            .aria_label(tr("entry.account.passphrase"))
                            .mask_toggle()
                            .disabled(blocked),
                    ))
                    .children(status_line)
                    .child(
                        Button::new("unlock")
                            .design_primary(cx)
                            .icon(IconName::Check)
                            .design_label(tr(if unlocking {
                                "entry.account.unlocking"
                            } else {
                                "entry.account.unlock"
                            }))
                            .loading(unlocking)
                            .design_disabled(blocked || nothing_to_unlock, cx)
                            .on_click(cx.listener(|this, _, window, cx| this.unlock(window, cx))),
                    );
                // A person's account on a daemon that offers the phrase: the
                // recovery is the user's own request, a secondary button with
                // its whole label.
                let recoverable = target.as_ref().filter(|id| {
                    let handle = self.store.read(cx);
                    (handle.store().offers_born_v3_creation()
                        || handle.entry_store().offers_born_v3_creation())
                        && handle
                            .entry_store()
                            .account(id)
                            .is_some_and(|a| a.kind == AccountKind::HumanInteractive)
                });
                if let Some(account) = recoverable.cloned() {
                    let name = self.account_name(&account, cx);
                    column = column.child(
                        Button::new(domain_id("account-recover", &account))
                            .design_secondary(cx)
                            .design_label(tr("recovery.entry.button"))
                            .accessibility_label(tr_args(
                                "recovery.entry.label",
                                &[("name", &name)],
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_recovery(account.clone(), window, cx);
                            })),
                    );
                }
            }
        }
        // With several held accounts the way back to the picker, quietly.
        if !cover && self.picker_reachable(cx) {
            column = column.child(
                Button::new("lock-back")
                    .design_text(cx)
                    .design_label(tr("entry.lock.back"))
                    .on_click(cx.listener(|this, _, window, cx| this.back_to_accounts(window, cx))),
            );
        }
        let dialog = if cover { None } else { self.render_remove_dialog(&self.remove_focus, cx) };
        let notice = self.removed_notice.as_ref().filter(|_| !cover).map(|name| {
            div()
                .id("lock-removed")
                .role(gpui_kit::Role::Status)
                .text_size(text_caption())
                .text_color(cx.theme().success)
                .child(tr_args("entry.remove.done", &[("name", name)]))
        });
        div()
            .id("entry-lock-frame")
            .relative()
            .size_full()
            .child(
                v_flex()
                    .id("entry-lock")
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(space(3.))
                    .p(space(4.))
                    .children(notice)
                    .child(column),
            )
            .children(dialog)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        Account, AccountId, AccountKind, AppLock, AppLockState, DomainEvent, EventEnvelope,
        LockState, Networking, SecureSessions, Store, Timestamp,
    };

    use super::{bound_account, display_name};

    /// A store fed the way the daemon's listing and app lock reads feed it.
    struct Daemon {
        store: Store,
        seq: u64,
    }

    impl Daemon {
        fn new() -> Self {
            Self { store: Store::new(), seq: 0 }
        }

        fn apply(&mut self, event: DomainEvent) {
            self.seq += 1;
            let envelope = EventEnvelope::new(self.seq, Timestamp(self.seq as i64), event);
            self.store.apply(&envelope).expect("applied");
        }

        fn account(&mut self, id: &str, lock_state: LockState, kind: AccountKind) {
            self.apply(DomainEvent::AccountUpdated(Account {
                id: AccountId::new(id),
                label: id.to_owned(),
                kind,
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
            }));
        }

        fn app_lock(&mut self, id: &str, enabled: bool, state: AppLockState) {
            self.apply(DomainEvent::AppLockChanged {
                account_id: AccountId::new(id),
                lock: AppLock { enabled, timeout_ms: 0, state, ..AppLock::default() },
            });
        }
    }

    fn id(id: &str) -> AccountId {
        AccountId::new(id)
    }

    /// R2-M2: account A is open behind its engaged app lock, account B is
    /// session-locked and sorts first. The page binds to A whatever was
    /// picked or presented, so A's code is never sent for B.
    #[test]
    fn an_engaged_app_lock_binds_the_page_to_its_own_account_only() {
        let mut d = Daemon::new();
        d.account("a-b-locked", LockState::Locked, AccountKind::HumanInteractive);
        d.account("a-z-open", LockState::Unlocked, AccountKind::HumanInteractive);
        d.app_lock("a-z-open", true, AppLockState::Locked);
        let (a, b) = (id("a-z-open"), id("a-b-locked"));
        assert!(d.store.app_lock_engaged(&a));
        assert!(!d.store.app_lock_engaged(&b));
        assert_eq!(bound_account(&d.store, None, None), Some(a.clone()), "not the first by id");
        assert_eq!(
            bound_account(&d.store, Some(&b), Some(&b)),
            Some(a.clone()),
            "an earlier pick or presentation of B is ignored"
        );
        // B's own app lock being on changes nothing: it is session-locked.
        d.app_lock("a-b-locked", true, AppLockState::Locked);
        assert!(!d.store.app_lock_engaged(&b));
        assert_eq!(bound_account(&d.store, Some(&b), None), Some(a.clone()));
        // Once A is open again, B is reached as an ordinary locked account.
        d.app_lock("a-z-open", true, AppLockState::Unlocked);
        assert_eq!(bound_account(&d.store, None, None), Some(b.clone()));
    }

    /// Several engaged app locks: the account the window presented last,
    /// else the first engaged one by id; never a session-locked one.
    #[test]
    fn with_several_engaged_app_locks_the_presented_account_wins() {
        let mut d = Daemon::new();
        d.account("a-1-locked", LockState::Locked, AccountKind::HumanInteractive);
        d.account("a-2-open", LockState::Unlocked, AccountKind::HumanInteractive);
        d.account("a-3-open", LockState::Unlocked, AccountKind::HumanInteractive);
        d.app_lock("a-2-open", true, AppLockState::Locked);
        d.app_lock("a-3-open", true, AppLockState::Locked);
        let presented = id("a-3-open");
        assert_eq!(bound_account(&d.store, None, Some(&presented)), Some(presented.clone()));
        assert_eq!(bound_account(&d.store, None, None), Some(id("a-2-open")));
        assert_eq!(
            bound_account(&d.store, Some(&id("a-1-locked")), Some(&id("a-1-locked"))),
            Some(id("a-2-open"))
        );
    }

    /// An engaged lock on an AI participant alone binds the page to nothing:
    /// it never falls through to another account's session lock.
    #[test]
    fn an_engaged_lock_on_an_agent_never_falls_through_to_a_locked_person() {
        let mut d = Daemon::new();
        d.account("a-1-person", LockState::Locked, AccountKind::HumanInteractive);
        d.account("a-2-agent", LockState::Unlocked, AccountKind::HeadlessAi);
        d.app_lock("a-2-agent", true, AppLockState::Locked);
        assert_eq!(bound_account(&d.store, Some(&id("a-1-person")), None), None);
    }

    /// The second case of R2-M2: two session-locked accounts with their app
    /// locks on are account locks (no app lock is engaged), so the user's
    /// pick decides and the picker stays reachable.
    #[test]
    fn session_locked_accounts_with_their_app_lock_on_are_account_locks() {
        let mut d = Daemon::new();
        d.account("a-1", LockState::Locked, AccountKind::HumanInteractive);
        d.account("a-2", LockState::Locked, AccountKind::HumanInteractive);
        d.app_lock("a-1", true, AppLockState::Locked);
        d.app_lock("a-2", true, AppLockState::Locked);
        assert!(!d.store.accounts().any(|a| d.store.app_lock_engaged(&a.id)));
        assert!(d.store.app_locked(&id("a-1")), "content stays covered all the same");
        assert_eq!(bound_account(&d.store, Some(&id("a-2")), None), Some(id("a-2")));
        assert_eq!(bound_account(&d.store, None, Some(&id("a-2"))), Some(id("a-2")));
        assert_eq!(bound_account(&d.store, None, None), Some(id("a-1")));
    }

    /// R2-F3: only the core id shape is hidden; a real name that starts with
    /// `account-` is shown.
    #[test]
    fn only_the_core_id_shape_is_no_name() {
        let named = |label: &str| {
            let mut d = Daemon::new();
            d.account("a-1", LockState::Locked, AccountKind::HumanInteractive);
            let mut account = d.store.account(&id("a-1")).cloned().expect("listed");
            account.label = label.to_owned();
            display_name(Some(&account)).to_string()
        };
        let fallback = crate::i18n::tr("entry.account.fallback").to_string();
        assert_eq!(named("account-team"), "account-team");
        assert_eq!(named(&format!("account-{}", "A".repeat(43))), fallback);
        assert_eq!(named(&format!("account-{}_-9", "x".repeat(40))), fallback);
        assert_eq!(
            named(&format!("account-{}", "A".repeat(42))),
            format!("account-{}", "A".repeat(42))
        );
        assert_eq!(named("a-1"), fallback, "the account's own id is no name");
        assert_eq!(named("  "), fallback);
        assert_eq!(named("Personal"), "Personal");
    }
}
