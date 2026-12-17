// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
    Account, AccountId, AccountKind, IntentKind, LockState, Networking, NodeId, SecretInput, Store,
    methods,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary, text_subheading};

use super::remove::LockNotice;
use super::{AccountPath, EntryPage};
use crate::i18n::{tr, tr_args, tr_count};
use crate::ids::domain_id;
use crate::route::{self, Accounts, AccountsRequest};

/// Takes the value of a masked input as a one-shot secret and clears it.
fn take_secret(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> SecretInput {
    let secret = SecretInput::new(input.read(cx).value().to_string());
    input.update(cx, |input, cx| input.set_value("", window, cx));
    secret
}

/// The name the daemon reports for `account`, when it is one: a label that
/// is empty, the account's own id or the shape of a core id is no name.
fn listed_name(account: Option<&Account>) -> Option<&str> {
    account.map(|a| a.label.trim()).filter(|label| {
        !label.is_empty()
            && account.is_none_or(|a| *label != a.id.as_str())
            && !is_ceremony_id(label)
    })
}

/// The name `account` is shown by: its display name, else "Account". A label
/// the daemon did not report stands in as the account's own id; that is no
/// name, so it is never shown.
pub(crate) fn display_name(account: Option<&Account>) -> SharedString {
    listed_name(account)
        .map_or_else(|| tr("entry.account.fallback"), |label| SharedString::from(label.to_owned()))
}

/// The avatar of a person account: the initial of its display name, or the
/// person glyph when it has none (the fallback word gives no initial).
pub(crate) fn person_avatar(account: Option<&Account>, cx: &App) -> gpui_kit::Div {
    let theme = ramflux_desktop_navigation::palette(cx);
    match listed_name(account) {
        Some(name) => crate::avatar::avatar(
            ramflux_desktop_navigation::row::initial(name),
            ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
            theme,
        ),
        None => crate::avatar::person_glyph(theme),
    }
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

/// The account a lock page binds to, from the rule of lead decision 10.17
/// (`rule`, see [`crate::route::accounts`]):
///
/// - the cover (row 1) binds to the presented account and to no other: a
///   pick made earlier and every other account are ignored, so a code typed
///   on the cover is never sent for another account;
/// - otherwise the closed person account the user picked, while it is
///   closed; else the first closed person account by id (with one closed
///   account, row 7, that is the one).
///
/// AI participants are started by the agent host and never bound here.
pub(crate) fn bound_account(
    store: &Store,
    rule: &Accounts,
    choice: Option<&AccountId>,
) -> Option<AccountId> {
    if let Accounts::Cover(account) = rule {
        return Some(account.clone());
    }
    let closed = |id: &&AccountId| store.account(id).is_some_and(|a| route::closed(store, a));
    choice
        .filter(closed)
        .cloned()
        .or_else(|| store.accounts().find(|a| route::closed(store, a)).map(|a| a.id.clone()))
}

/// The open person accounts (unlocked and not held by an app lock).
pub(super) fn open_people(store: &Store) -> std::collections::BTreeSet<AccountId> {
    store
        .accounts()
        .filter(|a| {
            a.kind != AccountKind::HeadlessAi
                && a.lock_state == LockState::Unlocked
                && !store.app_locked(&a.id)
        })
        .map(|a| a.id.clone())
        .collect()
}

impl EntryPage {
    /// Where the window stands for the accounts (lead decision 10.17).
    pub(super) fn rule(&self, cx: &App) -> Accounts {
        let handle = self.store.read(cx);
        route::accounts(handle.entry_store(), handle.presented_account(), handle.is_live())
    }

    /// The account the lock or unlock form unlocks (see [`bound_account`]).
    pub fn unlock_target(&self, cx: &App) -> Option<AccountId> {
        let rule = self.rule(cx);
        bound_account(self.store.read(cx).entry_store(), &rule, self.lock_choice.as_ref())
    }

    /// Whether the cover holds the window (row 1): the lock page stays bound
    /// to the presented account, with no picker and no other account's paths.
    fn app_held(&self, cx: &App) -> bool {
        matches!(self.rule(cx), Accounts::Cover(_))
    }

    /// Whether the account picker is reachable from the lock page: two or
    /// more closed person accounts, and not the cover.
    fn picker_reachable(&self, cx: &App) -> bool {
        !self.app_held(cx) && route::closed_people(self.store.read(cx).entry_store()) > 1
    }

    /// Whether the lock page shows the account picker instead of one
    /// account's lock form: several accounts are closed and the user has not
    /// picked one yet.
    pub fn shows_picker(&self, cx: &App) -> bool {
        self.picker_reachable(cx)
            && self.lock_choice.as_ref().is_none_or(|id| {
                let store = self.store.read(cx).entry_store();
                store.account(id).is_none_or(|a| !route::closed(store, a))
            })
    }

    /// Whether the user asked to add another account (create or restore)
    /// from the picker, a lock page or the account switcher: the shell shows
    /// the account step's paths then.
    pub fn adds_account(&self) -> bool {
        self.adding_account
    }

    /// Whether a request of the account switcher (or of the session-failed
    /// page) is shown over an open account: the lock page or the add paths
    /// take the window until the user goes back or an account opens.
    pub fn over_open(&self) -> bool {
        self.over_open
    }

    /// Remembers which accounts were open when the user asked for another
    /// one: the request ends once an account opens that was not.
    fn note_request(&mut self, cx: &App) {
        self.open_at_request = open_people(self.store.read(cx).entry_store());
        self.over_open = matches!(self.rule(cx), Accounts::Open(_));
    }

    /// Takes a request of the account switcher (rows 3 and 4 of lead
    /// decision 10.17). Ignored under the cover.
    pub fn request(
        &mut self,
        request: AccountsRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.app_held(cx) {
            return;
        }
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        if self.pairing_join_open {
            self.pairing_join.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
            self.pairing_join_open = false;
        }
        self.lock_notice = None;
        self.removed_notice = None;
        // A code typed on an earlier lock page no longer moves the window.
        self.store.update(cx, |handle, _| handle.forget_preference());
        match request {
            AccountsRequest::Unlock(account) => {
                self.adding_account = false;
                self.lock_choice = Some(account);
            }
            AccountsRequest::Add => {
                self.lock_choice = None;
                self.adding_account = true;
                // The add page opens at its choice, not a form left open.
                self.path = AccountPath::Create;
            }
            AccountsRequest::Picker => {
                self.lock_choice = None;
                self.adding_account = false;
            }
        }
        self.note_request(cx);
        // Nothing to show: no closed account to unlock or pick.
        if !self.adding_account && route::closed_people(self.store.read(cx).entry_store()) == 0 {
            self.over_open = false;
        }
        self.sync_lock_mark(window, cx);
        cx.notify();
    }

    /// The user picked `account` on the picker: its lock page opens.
    pub(super) fn choose_account(
        &mut self,
        account: AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        if self.pairing_join_open {
            self.pairing_join.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
            self.pairing_join_open = false;
        }
        self.lock_notice = None;
        self.removed_notice = None;
        self.store.update(cx, |handle, _| handle.forget_preference());
        self.adding_account = false;
        self.lock_choice = Some(account);
        if !self.over_open {
            self.note_request(cx);
        }
        self.sync_lock_mark(window, cx);
        cx.notify();
    }

    /// "Back to accounts" (or "Back") on a lock page or the add paths: over
    /// an open account the request ends (the account's page shows again);
    /// otherwise the picker shows again.
    fn back_to_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        if self.pairing_join_open {
            self.pairing_join.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
            self.pairing_join_open = false;
        }
        self.close_remove(cx);
        self.lock_notice = None;
        self.store.update(cx, |handle, _| handle.forget_preference());
        self.adding_account = false;
        self.lock_choice = None;
        self.over_open = false;
        cx.notify();
    }

    /// "Add another account" on the picker or a lock page: the create and
    /// restore paths.
    fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        self.store.update(cx, |handle, _| handle.forget_preference());
        self.lock_choice = None;
        self.adding_account = true;
        self.path = AccountPath::Create;
        if !self.over_open {
            self.note_request(cx);
        }
        cx.notify();
    }

    /// Ends the picker's choice, the add-account request and a request over
    /// an open account once an account opened that was not open when the
    /// user asked (it is presented now), or once the cover holds the window.
    /// A request over an open account also ends when no account is open any
    /// more (the page then follows rows 6-7).
    pub(super) fn sync_picker(&mut self, cx: &mut Context<Self>) {
        let pending = self.lock_choice.is_some() || self.adding_account || self.over_open;
        if !pending {
            return;
        }
        let rule = self.rule(cx);
        let opened = open_people(self.store.read(cx).entry_store())
            .iter()
            .any(|id| !self.open_at_request.contains(id));
        if (matches!(rule, Accounts::Cover(_)) || opened) && !self.holds_ceremony(cx) {
            // The cover took over (a pick made before it is stale), or the
            // account asked for opened (its preference is spent).
            if matches!(rule, Accounts::Cover(_)) && self.lock_choice.is_some() {
                self.store.update(cx, |handle, _| handle.forget_preference());
            }
            self.lock_choice = None;
            self.adding_account = false;
            self.over_open = false;
            self.pairing_join_open = false;
            cx.notify();
        } else if self.over_open && !matches!(rule, Accounts::Open(_)) {
            self.over_open = false;
            cx.notify();
        }
    }

    /// The name an account is shown by: its display name, else "Account".
    /// Never its id.
    pub(super) fn account_name(&self, id: &AccountId, cx: &App) -> SharedString {
        let handle = self.store.read(cx);
        display_name(handle.entry_store().account(id).or_else(|| handle.store().account(id)))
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
        self.code_edited = false;
        self.submitted = Some(account_id.clone());
        // Once open, the account is the one the window shows (10.17).
        let preferred = account_id.clone();
        self.store.update(cx, |handle, _| handle.prefer_account(preferred));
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
    pub(super) fn open_recovery(
        &mut self,
        account: AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            // Only its progress shows while it runs; "Content restored" and
            // "Done" wait for the job to report done and the listing.
            let held = self.full_restore.read(cx).held_running(cx);
            v_flex()
                .id("entry-restore-finishing")
                .test_support()
                .gap(space(3.))
                .children((!held).then(|| {
                    div()
                        .text_size(text_secondary())
                        .font_semibold()
                        .child(tr("settings.backup.job.installing"))
                }))
                .children(held.then(|| self.full_restore.clone()))
                .child(
                    h_flex()
                        .id("entry-restore-finishing-line")
                        .test_support()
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
        } else if self.pairing_join_open {
            self.pairing_join.clone().into_any_element()
        } else if (self.awaits_session(cx) || self.store.read(cx).is_auto_unlocking())
            && !self.adding_account
        {
            self.render_session_wait(cx).into_any_element()
        } else if accounts.is_empty() && !self.adding_account {
            self.render_paths(&store, cx).into_any_element()
        } else if self.adding_account {
            // "Add another account" (P1-16): one choice, create or restore,
            // with the way back aligned with the page's column.
            self.render_add_choice(&store, cx).into_any_element()
        } else {
            // A full restore that just finished (the account it installed
            // is listed now) stays in view until closed: above the unlock
            // when the account is locked; with "Open account" when the
            // daemon reopened it already (the shell holds this page).
            // The restore's own action row carries "Unlock with new code".
            let shown = self.full_restore.read(cx).followed_job(cx);
            v_flex()
                .gap(space(4.))
                .children(shown.is_some().then(|| self.full_restore.clone()))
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
        // Lead decision 10.17 row 4: a way to another account when several
        // are listed, else "Add another account"; never only "Try again".
        let (several, other_open) = {
            let store = self.store.read(cx).entry_store();
            let people = store.accounts().filter(|a| a.kind != AccountKind::HeadlessAi).count();
            let other = open_people(store).into_iter().find(|id| Some(id) != account.as_ref());
            (people > 1, other)
        };
        let key =
            if several { "entry.account.load_failed" } else { "entry.account.load_failed_single" };
        let text = tr_args(key, &[("name", &name)]);
        let way_out = if several {
            Button::new("entry-session-accounts")
                .design_secondary(cx)
                .design_label(tr("entry.lock.back"))
                .on_click(cx.listener(move |this, _, window, cx| match other_open.clone() {
                    // Another open account: its workspace.
                    Some(other) => {
                        this.store.update(cx, |handle, cx| handle.set_active_account(&other, cx));
                    }
                    // Else the picker of the closed accounts (or the one
                    // closed account's lock page), with the way back here.
                    None => this.request(AccountsRequest::Picker, window, cx),
                }))
        } else {
            Button::new("entry-session-add")
                .design_secondary(cx)
                .design_label(tr("entry.accounts.add"))
                .on_click(
                    cx.listener(|this, _, window, cx| {
                        this.request(AccountsRequest::Add, window, cx)
                    }),
                )
        };
        // The reason, for support, under collapsed technical details.
        let reason = self.store.read(cx).store().failures().last().map_or_else(
            || tr("entry.account.load_failed_timeout"),
            |f| crate::i18n::join(&f.method, &format!("{:?}", f.code)),
        );
        let open = self.session_details;
        let details = v_flex()
            .id("entry-session-technical")
            .test_support()
            .gap(space(1.))
            .child(
                h_flex().child(
                    Button::new("entry-session-details-toggle")
                        .ghost()
                        .small()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            ramflux_desktop_navigation::direction::forward_icon()
                        })
                        .label(tr("node.details"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.session_details = !this.session_details;
                            cx.notify();
                        })),
                ),
            )
            .when(open, |column| {
                column.child(
                    div()
                        .id("entry-session-reason")
                        .test_support()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(reason),
                )
            });
        v_flex()
            .id("entry-session-failed")
            .test_support()
            .gap(space(3.))
            .child(
                div()
                    .id("entry-session-failed-text")
                    // A div with no role is not in the accessibility tree, and the
                    // alert's own text is not exposed: this node carries the message.
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .child(Alert::error("entry-session-failed-alert", text)),
            )
            // The same short id line as the lock pages, so two accounts the
            // daemon did not name can be told apart.
            .children(account.as_ref().map(|id| {
                let short = SharedString::from(super::parts::short_id(id.as_str()));
                div()
                    .id("entry-session-short-id")
                    .aria_label(short.clone())
                    .test_support()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .child(short)
            }))
            // The way out, then "Try again" as the primary action, rightmost.
            .child(
                h_flex().gap(space(2.)).child(div().flex_1()).child(way_out).child(
                    Button::new("entry-session-retry")
                        .design_primary(cx)
                        .design_label(tr("entry.account.retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.retry_session(cx))),
                ),
            )
            .child(details)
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
        // Rows a lock page can unlock: closed, or held by an app lock
        // (lead decision 10.17); an agent's row never is.
        let (app_closed, closed): (Vec<AccountId>, Vec<AccountId>) = {
            let store = self.store.read(cx).entry_store();
            (
                store
                    .accounts()
                    .filter(|a| a.lock_state == LockState::Unlocked && store.app_locked(&a.id))
                    .map(|a| a.id.clone())
                    .collect(),
                store
                    .accounts()
                    .filter(|a| route::closed(store, a))
                    .map(|a| a.id.clone())
                    .collect(),
            )
        };
        let muted = cx.theme().muted_foreground;
        let palette = ramflux_desktop_navigation::palette(cx);
        let rows: Vec<AnyElement> = accounts
            .iter()
            .map(|account| {
                let name = display_name(Some(account));
                let held = closed.contains(&account.id);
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
                    .child(if account.kind != AccountKind::HeadlessAi {
                        person_avatar(Some(account), cx)
                    } else {
                        crate::avatar::avatar(
                            ramflux_desktop_navigation::row::initial(&name),
                            kind,
                            palette,
                        )
                    })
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
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(text_caption())
                                    .text_color(muted)
                                    .child(detail),
                            )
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
                        // An account a restore added waits for its recovery
                        // phrase: it does not update by itself.
                        let restored = self.full_restore.read(cx).restored_pending(&account.id, cx);
                        let (label, text) = if restored {
                            ("networking.restored_pending", "networking.restored_pending_text")
                        } else {
                            ("networking.pending", "networking.pending_text")
                        };
                        div()
                            .id(domain_id("account-networking", &account.id))
                            .role(gpui_kit::Role::Status)
                            .aria_label(tr(text))
                            .test_support()
                            .child(Tag::warning().small().child(tr(label)))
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
        set: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(id)
            .gap(space(1.))
            .children(options.iter().enumerate().map(|(ix, (value, label))| {
                let value = *value;
                let active = value == selected;
                let button = Button::new(domain_id(id, &ix)).small();
                let button =
                    if active { button.design_primary(cx) } else { button.design_secondary(cx) };
                button.selected(active).toggled(active).design_label(label.clone()).on_click(
                    cx.listener(move |this, _, window, cx| {
                        set(this, value, window, cx);
                        cx.notify();
                    }),
                )
            }))
            .into_any_element()
    }

    /// The node new accounts bind to, as a row of choices with "Add or
    /// review nodes".
    fn render_node_choice(&self, store: &Store, cx: &mut Context<Self>) -> AnyElement {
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
                // The node new accounts bind to is the filled chip with a
                // check; the others are outlined.
                let chip = Button::new(domain_id("entry-node-choice", &id)).small();
                let chip = if chosen {
                    chip.design_primary(cx).icon(IconName::Check)
                } else {
                    chip.design_secondary(cx)
                };
                chip.selected(chosen).design_label(label).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.node = Some(id.clone());
                        cx.notify();
                    },
                ))
            })
            .collect();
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
            )
            .into_any_element()
    }

    fn render_paths(&self, store: &Store, cx: &mut Context<Self>) -> impl IntoElement {
        let paths = [
            (AccountPath::Create, tr("entry.path.create")),
            (AccountPath::Restore, tr("entry.path.restore")),
            (AccountPath::Link, tr("entry.path.link")),
        ];
        let form = match self.path {
            AccountPath::Create => self.render_phrase_entry(cx),
            AccountPath::Restore => self.render_restore(cx),
            AccountPath::Link => self.render_link_entry(store, cx),
        };
        v_flex()
            .gap(space(3.))
            .child(self.segment(
                "entry-path",
                &paths,
                self.path,
                |this, path, window, cx| {
                    this.path = path;
                    if path == AccountPath::Link {
                        this.open_pairing_join(window, cx);
                    }
                },
                cx,
            ))
            .when(self.path != AccountPath::Restore, |col| {
                col.child(self.render_node_choice(store, cx))
            })
            .child(form)
    }

    /// "Add another account" next to existing accounts: the way back, then
    /// one choice: "Restore from backup" (secondary) and "Create account"
    /// (primary, rightmost); the restore form replaces the choice, and the
    /// way back then returns to the choice.
    fn render_add_choice(&self, store: &Store, cx: &mut Context<Self>) -> impl IntoElement {
        let key =
            if self.path == AccountPath::Restore || self.over_open || !self.picker_reachable(cx) {
                "entry.lock.back_plain"
            } else {
                "entry.lock.back"
            };
        // The way back lines up with the content's left edge: the button's
        // own inset is taken back.
        let back = h_flex()
            .margin_start(ramflux_desktop_navigation::scale::design_px(-12.0))
            .child(Button::new("account-add-back").design_text(cx).design_label(tr(key)).on_click(
                cx.listener(|this, _, window, cx| {
                    if this.path == AccountPath::Restore {
                        this.path = AccountPath::Create;
                        cx.notify();
                    } else {
                        this.back_to_accounts(window, cx);
                    }
                }),
            ));
        // With no usable node "Create account" waits for one.
        let no_node = self.target_node(store).is_none();
        let body = match self.path {
            AccountPath::Restore => self.render_restore(cx),
            AccountPath::Create | AccountPath::Link => v_flex()
                .id("account-add-choice")
                .test_support()
                .gap(space(3.))
                .child(
                    div()
                        .text_size(text_secondary())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("ceremony.entry.help")),
                )
                .child(self.render_node_choice(store, cx))
                .children(no_node.then(|| {
                    div()
                        .id("account-add-no-node")
                        .test_support()
                        .text_size(text_secondary())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("entry.node.add_first"))
                }))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(space(2.))
                        .child(div().flex_1())
                        .child(
                            Button::new("entry-add-restore")
                                .design_secondary(cx)
                                .design_label(tr("entry.path.restore"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.path = AccountPath::Restore;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("entry-add-link")
                                .design_secondary(cx)
                                .design_label(tr("entry.path.link"))
                                .design_disabled(no_node, cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_pairing_join(window, cx);
                                })),
                        )
                        .child(
                            Button::new("account-create-phrase")
                                .design_primary(cx)
                                .design_label(tr("entry.path.create"))
                                .design_disabled(no_node, cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_ceremony(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        };
        v_flex().id("entry-add-account").test_support().gap(space(3.)).child(back).child(body)
    }

    /// Opens the creation ceremony on the target node.
    fn open_ceremony(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let node = self.target_node(self.store.read(cx).store());
        self.ceremony.update(cx, |panel, cx| {
            panel.set_node(node, cx);
            panel.open(window, cx);
        });
        self.ceremony_open = true;
        cx.notify();
    }

    /// Opens the Phone -> Desktop device-pairing joiner flow on the target node.
    pub fn open_pairing_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let node = self.target_node(self.store.read(cx).store());
        self.pairing_join.update(cx, |panel, cx| {
            panel.set_node(node, cx);
            panel.open(window, cx);
        });
        self.pairing_join_open = true;
        cx.notify();
    }

    /// "Link this device": joins an existing account from a primary device.
    fn render_link_entry(&self, store: &Store, cx: &mut Context<Self>) -> AnyElement {
        let no_node = self.target_node(store).is_none();
        v_flex()
            .id("account-link-device-entry")
            .test_support()
            .gap(space(3.))
            .child(
                div()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("pairing.joiner.entry_help")),
            )
            .children(no_node.then(|| {
                div()
                    .id("account-link-no-node")
                    .test_support()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("entry.node.add_first"))
            }))
            .child(
                h_flex().child(
                    Button::new("account-link-device")
                        .design_primary(cx)
                        .design_label(tr("entry.path.link"))
                        .design_disabled(no_node, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_pairing_join(window, cx);
                        })),
                ),
            )
            .into_any_element()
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
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_ceremony(window, cx)),
                        ),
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
                    .child(person_avatar(
                        {
                            let handle = self.store.read(cx);
                            handle.entry_store().account(id).or_else(|| handle.store().account(id))
                        },
                        cx,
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
                    // Lead decision 13: the short id line of the picker row
                    // (at most 8 characters, never the full id), so two
                    // accounts without a known name can be told apart.
                    .child({
                        let short = SharedString::from(super::parts::short_id(id.as_str()));
                        div()
                            .id("lock-short-id")
                            .aria_label(short.clone())
                            .test_support()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(short)
                    })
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
            let wrong_code = refusal == Some(ramflux_desktop_core::AppLockCodeRefusal::Wrong)
                && !self.code_edited;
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
            let refused_text = last_refusal.filter(|_| !unlocking && !self.code_edited);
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
                // With the attempts left the daemon reports, the same line
                // carries the count; until the lock is read again it does not.
                let text = match lock_state.and_then(|lock| lock.code_attempts_left) {
                    Some(left) if left > 0 => {
                        tr_count("entry.app_lock.wrong_code_left", u64::from(left))
                    }
                    _ => tr("entry.app_lock.wrong_code"),
                };
                Some(("lock-wrong-code", text))
            } else if refused_text.is_some() {
                Some(("lock-refused", tr("backend.failure.generic")))
            } else if self.lock_notice == Some(LockNotice::WrongCode) && !exhausted {
                Some(("lock-recovery-wrong-code", tr("recovery.ended.wrong_code")))
            } else {
                None
            };
            // A wait is announced once, when it starts; later ticks keep the
            // line's text current for a reader who moves to it, silently.
            let status_line = status.map(|(id, text)| {
                let announced = waiting && {
                    let mut kept = self.wait_announced.borrow_mut();
                    let said = *kept == Some(id);
                    *kept = Some(id);
                    said
                };
                if !waiting {
                    *self.wait_announced.borrow_mut() = None;
                }
                super::parts::status_line(id, text, announced, cx)
            });
            if status_line.is_none() {
                *self.wait_announced.borrow_mut() = None;
            }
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
                            .test_support()
                            .role(gpui_kit::Role::Status)
                            .aria_label(tr("entry.app_lock.exhausted_body"))
                            .text_size(text_caption())
                            .text_color(muted)
                            .child(tr("entry.app_lock.exhausted_body")),
                    )
                    // The one further try after an accepted phrase failed:
                    // one status line directly above Recover.
                    .children((self.lock_notice == Some(LockNotice::WrongCode)).then(|| {
                        super::parts::status_line(
                            "lock-recovery-wrong-code",
                            tr("recovery.ended.wrong_code"),
                            false,
                            cx,
                        )
                    }))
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
        // The ways off an account's lock page (never the cover's, 10.17
        // row 1): back to the picker with several closed accounts, back to
        // the open account a request came from, and with one closed account
        // "Add another account" (row 7).
        if !cover && (self.over_open || self.picker_reachable(cx)) {
            let key = if self.over_open { "entry.lock.back_plain" } else { "entry.lock.back" };
            column = column.child(
                Button::new("lock-back")
                    .design_text(cx)
                    .design_label(tr(key))
                    .on_click(cx.listener(|this, _, window, cx| this.back_to_accounts(window, cx))),
            );
        }
        if !cover && !self.over_open && self.rule(cx) == Accounts::Closed(1) {
            column = column.child(
                Button::new("lock-add")
                    .design_text(cx)
                    .design_label(tr("entry.accounts.add"))
                    .on_click(cx.listener(|this, _, window, cx| this.add_account(window, cx))),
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
    }

    fn id(id: &str) -> AccountId {
        AccountId::new(id)
    }

    fn lock(d: &mut Daemon, id: &str, state: AppLockState, reason: &str) {
        d.apply(DomainEvent::AppLockChanged {
            account_id: AccountId::new(id),
            lock: AppLock {
                enabled: true,
                timeout_ms: 0,
                state,
                reason: Some(reason.to_owned()),
                // Core reports a lock it closed after an unlock in this run
                // as engaged; one never opened since it started is not.
                engaged: Some(reason != "cold_start"),
                ..AppLock::default()
            },
        });
    }

    /// Which account a lock page binds to, for each state of the rule of
    /// lead decision 10.17 (R2-M2, R3-M1, R3-F3): the cover binds to the
    /// presented account only, whatever was picked; an account's own lock
    /// page binds to the pick while it is closed, else the first closed
    /// person account; an agent is never bound.
    #[test]
    fn a_lock_page_binds_by_the_rule() {
        use crate::route::{Accounts, accounts};
        let person = AccountKind::HumanInteractive;
        let agent = AccountKind::HeadlessAi;
        // R2-M2: A presented and held by its engaged app lock; B session
        // locked and first by id: the cover binds to A, a pick of B is ignored.
        let mut d = Daemon::new();
        d.account("a-b-locked", LockState::Locked, person);
        d.account("a-z-open", LockState::Unlocked, person);
        lock(&mut d, "a-z-open", AppLockState::Locked, "manual");
        let (a, b) = (id("a-z-open"), id("a-b-locked"));
        let rule = accounts(&d.store, Some(&a), true);
        assert_eq!(rule, Accounts::Cover(a.clone()));
        assert_eq!(bound_account(&d.store, &rule, Some(&b)), Some(a.clone()));
        // Core's hard app lock closed A's session: still A's cover.
        d.account("a-z-open", LockState::Locked, person);
        let rule = accounts(&d.store, Some(&a), true);
        assert_eq!(bound_account(&d.store, &rule, Some(&b)), Some(a.clone()));
        // R3-M1: two accounts with app lock on after a restart (cold start);
        // B picked and unlocked: B is shown, A never covers it.
        let mut d = Daemon::new();
        d.account("a-1", LockState::Locked, person);
        d.account("a-2", LockState::Locked, person);
        lock(&mut d, "a-1", AppLockState::Locked, "cold_start");
        lock(&mut d, "a-2", AppLockState::Locked, "cold_start");
        let rule = accounts(&d.store, None, true);
        assert_eq!(rule, Accounts::Closed(2), "the picker");
        assert_eq!(bound_account(&d.store, &rule, Some(&id("a-2"))), Some(id("a-2")));
        assert_eq!(bound_account(&d.store, &rule, None), Some(id("a-1")));
        d.account("a-2", LockState::Unlocked, person);
        lock(&mut d, "a-2", AppLockState::Unlocked, "authenticated");
        let rule = accounts(&d.store, Some(&id("a-2")), true);
        assert_eq!(rule, Accounts::Open(id("a-2")));
        // From B's switcher, A's own lock page binds to A.
        assert_eq!(bound_account(&d.store, &rule, Some(&id("a-1"))), Some(id("a-1")));
        // R3-F3: an agent whose app lock reads as engaged binds nothing and
        // hides nothing: the person account stays reachable.
        let mut d = Daemon::new();
        d.account("a-1-person", LockState::Locked, person);
        d.account("a-2-agent", LockState::Unlocked, agent);
        lock(&mut d, "a-2-agent", AppLockState::Locked, "unreadable");
        let rule = accounts(&d.store, Some(&id("a-2-agent")), true);
        assert_eq!(rule, Accounts::Closed(1));
        assert_eq!(bound_account(&d.store, &rule, Some(&id("a-2-agent"))), Some(id("a-1-person")));
        assert_eq!(bound_account(&d.store, &rule, None), Some(id("a-1-person")));
        let mut d = Daemon::new();
        d.account("a-2-agent", LockState::Unlocked, agent);
        lock(&mut d, "a-2-agent", AppLockState::Locked, "unreadable");
        let rule = accounts(&d.store, None, true);
        assert_eq!(rule, Accounts::NoPerson);
        assert_eq!(bound_account(&d.store, &rule, None), None);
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
