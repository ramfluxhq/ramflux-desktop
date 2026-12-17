// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Account: the active account, the app lock (with "Lock now"),
//! passphrase rotation (two masked inputs handed to the root as
//! secrets), and the username claim (a name and the recovery phrase that
//! authorizes it, handed to the root as a secret). Masked inputs are cleared
//! the moment they are taken.

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, SharedString, TestSupportExt as _, Window, div};
use ramflux_desktop_core::{
    Account, AccountId, AppLockCodeRefusal, AppLockState, IntentKind, LockState, SecretInput,
    Store, UiEventKind, UsernameClaim, methods,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::space;

use super::{SectionContext, SettingsSection, design, note};
use crate::i18n::{self, tr, tr_args};
use crate::root::SUBMITTED;
use crate::style::DesignButton as _;

/// The masked inputs of the account section, owned by the settings page.
pub struct AccountInputs {
    /// Current passphrase (rotation).
    pub current: Entity<InputState>,
    /// New passphrase (rotation).
    pub next: Entity<InputState>,
    /// The new passphrase typed a second time (rotation).
    pub repeat: Entity<InputState>,
    /// The username to claim (or change to), typed with or without `@`.
    pub username: Entity<InputState>,
    /// The recovery phrase that authorizes the username change.
    pub username_phrase: Entity<InputState>,
    /// Whether this computer has a username centre to claim against, read
    /// once when the settings page opens.
    pub username_configured: bool,
    /// Set for a moment after the username status was asked for again, so
    /// repeated presses do not repeat the read.
    pub refresh_cooldown: std::rc::Rc<std::cell::Cell<bool>>,
    /// The account code typed into the app lock sheet (masked).
    pub app_lock_code: Entity<InputState>,
    /// The last app lock wait the window saw, and when it saw it.
    pub code_clock: std::rc::Rc<std::cell::Cell<Option<(u64, std::time::Instant)>>>,
    /// Whether a refresh for the app lock countdown is already scheduled.
    pub code_ticking: std::rc::Rc<std::cell::Cell<bool>>,
    /// Inline confirmation state for removing own avatar.
    pub avatar_confirm_remove: std::rc::Rc<std::cell::Cell<bool>>,
    /// Local busy flag while an avatar upload or removal is in flight.
    pub avatar_busy: std::rc::Rc<std::cell::Cell<bool>>,
    /// Set briefly after the user copies their own `@username`.
    pub username_copied: std::rc::Rc<std::cell::Cell<bool>>,
}

/// How long the status refresh ignores further presses.
const REFRESH_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(2);

/// Clears every masked and typed input of the account section (leaving the
/// section, locking the account or switching accounts), the account code
/// included.
pub(super) fn clear_inputs(inputs: &AccountInputs, window: &mut Window, cx: &mut App) {
    for input in
        [&inputs.current, &inputs.next, &inputs.repeat, &inputs.username, &inputs.username_phrase]
    {
        input.update(cx, |input, cx| input.set_value("", window, cx));
    }
    clear_code(&inputs.app_lock_code, window, cx);
}

/// Empties the account code input and masks it again (a code revealed once
/// is not shown, or copyable, in the next sheet).
pub(super) fn clear_code(code: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    code.update(cx, |input, cx| {
        input.set_value("", window, cx);
        input.set_masked(true, window, cx);
    });
}

/// The account the section is about, and whether it is unlocked: the key of
/// what the typed inputs belong to.
pub(super) fn input_scope(context: &SectionContext, cx: &App) -> (Option<AccountId>, bool) {
    active_account(context, cx)
        .map_or((None, false), |a| (Some(a.id.clone()), a.lock_state == LockState::Unlocked))
}

pub(super) fn active_account(context: &SectionContext, cx: &App) -> Option<Account> {
    let handle = context.store.read(cx);
    let store = handle.store();
    handle
        .active_account()
        .and_then(|id| store.account(id))
        .or_else(|| store.accounts().find(|a| a.lock_state == LockState::Unlocked))
        .cloned()
}

/// The line under the username form: what the last claim or change of
/// `account` says, whether it is a failure, and whether the status can be
/// read again (the claim is still publishing and waits for a refresh).
struct ClaimStatus {
    text: SharedString,
    failed: bool,
    refresh: Option<Option<String>>,
}

fn claim_status(store: &Store, account: &AccountId) -> Option<ClaimStatus> {
    let claim = store.username_claim(account)?;
    let refresh = match claim {
        UsernameClaim::StillPublishing { operation_id, .. } => Some(operation_id.clone()),
        _ => None,
    };
    let failed = matches!(claim, UsernameClaim::Failed { .. });
    let text = match claim {
        UsernameClaim::Publishing { .. } => tr("settings.account.username_publishing"),
        UsernameClaim::StillPublishing { .. } => tr("settings.account.username_unsettled"),
        UsernameClaim::Committed { .. } => tr("settings.account.username_committed"),
        UsernameClaim::Failed { code, retry_after_ms, .. } => match code.as_str() {
            "username_taken" => tr("username.error.taken"),
            "authentication_required" => tr("username.error.authentication"),
            "invalid_username" => tr("username.error.invalid"),
            "aborted" => tr("username.error.aborted"),
            _ => i18n::username_refusal(code, *retry_after_ms),
        },
    };
    Some(ClaimStatus { text, failed, refresh })
}

fn take(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> SecretInput {
    let secret = SecretInput::new(input.read(cx).value().to_string());
    input.update(cx, |input, cx| input.set_value("", window, cx));
    secret
}

/// The account section.
pub fn page(context: &SectionContext, inputs: &AccountInputs, cx: &App) -> SettingPage {
    let account = active_account(context, cx);
    let app_lock = app_lock_item(context, account.as_ref().map(|a| a.id.clone()), inputs);
    let sink = context.sink(SettingsSection::Account);
    let username_configured = inputs.username_configured;
    // Design G01: the current account (its row with a "Current" chip, the
    // default node and device) and the passphrase change, each a section of
    // the 760 px column. The one manual lock is the app lock's Lock now.
    let current = {
        let account = account.clone();
        let store = context.store.clone();
        let avatar_sink = sink.clone();
        let avatar_confirm = inputs.avatar_confirm_remove.clone();
        let avatar_busy = inputs.avatar_busy.clone();
        let username_copied = inputs.username_copied.clone();
        SettingItem::render(move |_, _, cx: &mut App| {
            // The username the directory reports, or why it cannot be used
            // (a daemon without a provisioned directory refuses; claiming
            // and changing then wait for it).
            let handle = store.read(cx);
            let st = handle.store();
            let known_username = match st.username() {
                Some(ramflux_desktop_core::UsernameStatus::Known(Some(name))) => {
                    Some(SharedString::from(format!("@{name}")))
                }
                _ => None,
            };
            let username = match st.username() {
                Some(ramflux_desktop_core::UsernameStatus::Known(Some(name))) => {
                    SharedString::from(format!("@{name}"))
                }
                Some(ramflux_desktop_core::UsernameStatus::Known(None)) => {
                    tr("settings.account.username_none")
                }
                // Why is for the log; the line says it in one sentence.
                Some(ramflux_desktop_core::UsernameStatus::Unavailable(_)) => {
                    tr("settings.account.username_unavailable")
                }
                None => tr("settings.account.username_unknown"),
            };
            let own_avatar = st.own_avatar().clone();
            let section =
                design::section("account-current", tr("settings.account.current_title"), cx);
            let Some(a) = account.clone() else {
                return section.child(note("settings.account.none", cx)).into_any_element();
            };
            let state = tr(match a.lock_state {
                LockState::Unlocked => "settings.account.unlocked",
                _ => "settings.account.locked",
            });
            let node = a
                .node_id
                .as_ref()
                .map_or_else(|| tr("settings.account.no_node"), |id| id.to_string().into());
            let device = a
                .device_id
                .clone()
                .map_or_else(|| tr("settings.account.no_device"), SharedString::from);
            // The username rides on the account's own line (no taller page).
            let named = tr_args("settings.account.username_line", &[("username", &username)]);
            let display = crate::entry::display_name(Some(&a));
            let palette = ramflux_desktop_navigation::palette(cx);
            let unlocked = a.lock_state == LockState::Unlocked;
            let confirming = avatar_confirm.get();
            let busy = own_avatar.busy || avatar_busy.get();
            if own_avatar.error.is_some() || !own_avatar.busy {
                avatar_busy.set(false);
            }
            let pick_sink = avatar_sink.clone();
            let pick_busy = avatar_busy.clone();
            let pick_confirm = avatar_confirm.clone();
            let remove_confirm = avatar_confirm.clone();
            let confirm_sink = avatar_sink.clone();
            let confirm_flag = avatar_confirm.clone();
            let confirm_busy = avatar_busy.clone();
            let cancel_flag = avatar_confirm.clone();
            let avatar_controls = h_flex()
                .id("account-avatar-row")
                .gap(space(3.))
                .items_center()
                .py(space(2.))
                .child(crate::avatar::avatar_with_image(
                    ramflux_desktop_navigation::row::initial(&display),
                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                    own_avatar.local_path.as_deref(),
                    palette,
                ))
                .child(
                    gpui_kit::component::v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(space(1.))
                        .child(
                            h_flex()
                                .gap(space(2.))
                                .flex_wrap()
                                .child(
                                    gpui_kit::component::button::Button::new(
                                        "account-avatar-change",
                                    )
                                    .small()
                                    .design_secondary(cx)
                                    .disabled(!unlocked || busy)
                                    .design_label(tr("settings.account.avatar_change"))
                                    .on_click(
                                        move |_, window, cx| {
                                            pick_confirm.set(false);
                                            let paths =
                                                cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                                    files: true,
                                                    directories: false,
                                                    multiple: false,
                                                    prompt: Some(tr(
                                                        "settings.account.avatar_pick_prompt",
                                                    )),
                                                });
                                            let sink = pick_sink.clone();
                                            let busy = pick_busy.clone();
                                            window
                                                .spawn(cx, async move |cx| {
                                                    if let Ok(Ok(Some(chosen))) = paths.await
                                                        && let Some(path) =
                                                            chosen.into_iter().next()
                                                    {
                                                        let source_path =
                                                            path.to_string_lossy().into_owned();
                                                        let _ = cx.update(|window, cx| {
                                                            busy.set(true);
                                                            sink.emit(
                                                                UiEventKind::OwnAvatarSetRequested {
                                                                    source_path,
                                                                },
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                })
                                                .detach();
                                        },
                                    ),
                                )
                                .when(own_avatar.has_avatar && !confirming, |row| {
                                    row.child(
                                        gpui_kit::component::button::Button::new(
                                            "account-avatar-remove",
                                        )
                                        .small()
                                        .ghost()
                                        .disabled(!unlocked || busy)
                                        .label(tr("settings.account.avatar_remove"))
                                        .on_click(
                                            move |_, window, _| {
                                                remove_confirm.set(true);
                                                window.refresh();
                                            },
                                        ),
                                    )
                                })
                                .when(own_avatar.has_avatar && confirming, |row| {
                                    row.child(
                                        gpui_kit::component::button::Button::new(
                                            "account-avatar-remove-confirm",
                                        )
                                        .small()
                                        .design_danger(cx)
                                        .disabled(!unlocked || busy)
                                        .design_label(tr("settings.account.avatar_remove_confirm"))
                                        .on_click(
                                            move |_, window, cx| {
                                                confirm_flag.set(false);
                                                confirm_busy.set(true);
                                                confirm_sink.emit(
                                                    UiEventKind::OwnAvatarRemoveRequested,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                    .child(
                                        gpui_kit::component::button::Button::new(
                                            "account-avatar-remove-cancel",
                                        )
                                        .small()
                                        .ghost()
                                        .label(tr("action.cancel"))
                                        .on_click(
                                            move |_, window, _| {
                                                cancel_flag.set(false);
                                                window.refresh();
                                            },
                                        ),
                                    )
                                }),
                        )
                        .when(busy, |col| col.child(note("settings.account.avatar_updating", cx)))
                        .when_some(own_avatar.error.as_deref(), |col, err_key| {
                            col.child(
                                div()
                                    .id("account-avatar-error")
                                    .text_size(ramflux_desktop_navigation::scale::text_secondary())
                                    .text_color(gpui_kit::component::ActiveTheme::theme(cx).danger)
                                    .child(tr(err_key))
                                    .test_support(),
                            )
                        }),
                )
                .test_support();
            let copied = username_copied.get();
            let trailing = h_flex()
                .gap(space(2.))
                .items_center()
                .children(known_username.map(|handle| {
                    let copied_flag = username_copied.clone();
                    gpui_kit::component::button::Button::new("account-username-copy")
                        .ghost()
                        .small()
                        .icon(if copied {
                            gpui_kit::assets::IconName::Check
                        } else {
                            gpui_kit::assets::IconName::Copy
                        })
                        .label(tr(if copied {
                            "dock.contacts.card.copied"
                        } else {
                            "secret_field.copy"
                        }))
                        .accessibility_label(tr("settings.account.username_copy"))
                        .tooltip(tr("settings.account.username_copy"))
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                handle.to_string(),
                            ));
                            copied_flag.set(true);
                            window.refresh();
                            let flag = copied_flag.clone();
                            window
                                .spawn(cx, async move |cx| {
                                    cx.background_executor().timer(REFRESH_COOLDOWN).await;
                                    flag.set(false);
                                    cx.update(|window, _| window.refresh()).ok();
                                })
                                .detach();
                        })
                }))
                .child(design::chip(tr("settings.account.current_chip"), cx))
                .into_any_element();
            section
                .child(avatar_controls)
                .child(div().id("account-username").test_support().aria_label(username).child(
                    design::row(
                        ramflux_desktop_navigation::row::list_text(&display),
                        i18n::join(&i18n::join(&i18n::account_kind(a.kind), &state), &named),
                        Some(trailing),
                        cx,
                    ),
                ))
                .child(design::row(
                    tr("settings.account.default_node"),
                    tr_args(
                        "settings.account.node_device",
                        &[("node", node.as_ref()), ("device", device.as_ref())],
                    ),
                    None,
                    cx,
                ))
                .into_any_element()
        })
    };
    let rotation = {
        let current = inputs.current.clone();
        let next = inputs.next.clone();
        let repeat = inputs.repeat.clone();
        let root = context.root.clone();
        let store = context.store.clone();
        let account = account.as_ref().map(|a| a.id.clone());
        SettingItem::render(move |_, _, cx: &mut App| {
            let (current, next, repeat, root, store, account) = (
                current.clone(),
                next.clone(),
                repeat.clone(),
                root.clone(),
                store.clone(),
                account.clone(),
            );
            // Hide the separate rotate form while the inline App Lock code
            // setup reuses the new/repeat inputs below.
            if account.as_ref().is_some_and(|id| store.read(cx).app_lock_setup_for(id).is_some()) {
                return h_flex().into_any_element();
            }
            let has_stored =
                account.as_ref().is_some_and(|id| store.read(cx).has_stored_credential(id));
            // The two new codes must agree before anything is sent.
            let (typed, again) =
                (next.read(cx).value().to_string(), repeat.read(cx).value().to_string());
            let mismatch = !again.is_empty() && typed != again;
            // The same six-digit rule as at creation, said before anything is sent.
            let problem = (!typed.is_empty())
                .then(|| ramflux_desktop_core::check_account_code(&typed).err())
                .flatten();
            let ready = !typed.is_empty() && typed == again && problem.is_none();
            design::section("account-rotate", tr("settings.account.rotate_title"), cx)
                .child(super::presentation::field(
                    tr("settings.account.current"),
                    crate::secret_field::no_copy(
                        Input::new(&current)
                            .id("rotate-current")
                            .aria_label(tr("settings.account.current"))
                            .mask_toggle()
                            .large(),
                    ),
                    cx,
                ))
                .child(super::presentation::field(
                    tr("settings.account.next"),
                    crate::secret_field::no_copy(
                        Input::new(&next)
                            .id("rotate-next")
                            .aria_label(tr("settings.account.next"))
                            .mask_toggle()
                            .large(),
                    ),
                    cx,
                ))
                .child(design::help(tr("settings.account.code_help"), cx))
                .child(super::presentation::field(
                    tr("settings.account.repeat"),
                    crate::secret_field::no_copy(
                        Input::new(&repeat)
                            .id("rotate-repeat")
                            .aria_label(tr("settings.account.repeat"))
                            .mask_toggle()
                            .large(),
                    ),
                    cx,
                ))
                .children(problem.map(|problem| {
                    let key = match problem {
                        ramflux_desktop_core::AccountCodeProblem::NotSixDigits => {
                            "ceremony.code.not_six_digits"
                        }
                        ramflux_desktop_core::AccountCodeProblem::Trivial => {
                            "ceremony.code.trivial"
                        }
                    };
                    div()
                        .id("rotate-code-problem")
                        .role(gpui_kit::Role::Status)
                        .text_size(gpui_kit::rems(
                            ramflux_desktop_navigation::palette(cx).size_secondary / 15.0,
                        ))
                        .text_color(ramflux_desktop_navigation::palette(cx).warning)
                        .child(tr(key))
                }))
                .children(mismatch.then(|| {
                    div()
                        .id("rotate-mismatch")
                        .role(gpui_kit::Role::Status)
                        .text_size(gpui_kit::rems(
                            ramflux_desktop_navigation::palette(cx).size_secondary / 15.0,
                        ))
                        .text_color(ramflux_desktop_navigation::palette(cx).danger)
                        .child(tr("settings.account.mismatch"))
                }))
                .child(
                    h_flex().child(
                        crate::style::primary_button("settings-rotate", cx)
                            .label(tr("settings.account.rotate"))
                            .design_disabled(!ready, cx)
                            .on_click(move |_, window, cx| {
                                let old = take(&current, window, cx);
                                let new = take(&next, window, cx);
                                let _ = take(&repeat, window, cx);
                                let Some(account_id) = account.clone() else { return };
                                if old.is_empty() && has_stored {
                                    store.update(cx, |handle, cx| {
                                        handle
                                            .submit_rotate_with_stored_current(account_id, new, cx);
                                    });
                                    return;
                                }
                                let kind = IntentKind::RotatePassphrase {
                                    account_id,
                                    current: old,
                                    next: new,
                                };
                                root.update(cx, |root, cx| {
                                    root.submit_secret(kind, window, cx);
                                });
                            }),
                    ),
                )
                .into_any_element()
        })
    };
    // Claim or change this account's username. The recovery phrase is taken
    // with the name and handed to the root as a secret; it never stays in
    // the field.
    let claim = {
        let name = inputs.username.clone();
        let phrase = inputs.username_phrase.clone();
        let root = context.root.clone();
        let store = context.store.clone();
        let account = account.as_ref().map(|a| a.id.clone());
        let sink = sink.clone();
        let cooldown = inputs.refresh_cooldown.clone();
        SettingItem::render(move |_, _, cx: &mut App| {
            let Some(account_id) = account.clone() else { return h_flex().into_any_element() };
            // A build or computer without a username centre cannot claim one:
            // the section says so and offers no form.
            if !username_configured {
                return design::section(
                    "account-username-claim",
                    tr("settings.account.username_claim_title"),
                    cx,
                )
                .child(design::help(tr("settings.account.username_not_set_up"), cx))
                .into_any_element();
            }
            // Hide the claim form when the active node reports usernames are
            // unavailable so the page does not show contradictory copy and inputs.
            if matches!(
                store.read(cx).store().username(),
                Some(ramflux_desktop_core::UsernameStatus::Unavailable(_))
            ) {
                return design::section(
                    "account-username-claim",
                    tr("settings.account.username_claim_title"),
                    cx,
                )
                .child(design::help(tr("settings.account.username_unavailable"), cx))
                .into_any_element();
            }
            let (name, phrase, root, store, sink) =
                (name.clone(), phrase.clone(), root.clone(), store.clone(), sink.clone());
            let status = claim_status(store.read(cx).store(), &account_id);
            let section = design::section(
                "account-username-claim",
                tr("settings.account.username_claim_title"),
                cx,
            )
            .child(design::help(tr("settings.account.username_help"), cx))
            .child(super::presentation::field(
                tr("settings.account.username_name"),
                Input::new(&name)
                    .id("username-name")
                    .aria_label(tr("settings.account.username_name"))
                    .large(),
                cx,
            ))
            .child(super::presentation::field(
                tr("settings.account.username_phrase"),
                crate::secret_field::no_copy(
                    Input::new(&phrase)
                        .id("username-phrase")
                        .aria_label(tr("settings.account.username_phrase"))
                        .mask_toggle()
                        .large(),
                ),
                cx,
            ))
            .children(status.as_ref().map(|status| {
                if status.failed {
                    div()
                        .id("account-username-error")
                        .role(gpui_kit::Role::Alert)
                        .test_support()
                        .text_size(ramflux_desktop_navigation::scale::text_secondary())
                        .text_color(ramflux_desktop_navigation::palette(cx).danger)
                        .child(status.text.clone())
                        .into_any_element()
                } else {
                    design::help(status.text.clone(), cx).into_any_element()
                }
            }));
            let cooling = cooldown.get();
            let refresh = status.and_then(|s| s.refresh).map(|operation_id| {
                let cooldown = cooldown.clone();
                h_flex().child(
                    crate::style::secondary_button("settings-username-refresh", cx)
                        .label(tr("settings.account.username_refresh"))
                        .design_disabled(cooling, cx)
                        .on_click(move |_, window, cx| {
                            if cooldown.replace(true) {
                                return;
                            }
                            sink.emit(
                                UiEventKind::UsernameStatusRefreshRequested {
                                    operation_id: operation_id.clone(),
                                },
                                window,
                                cx,
                            );
                            window.refresh();
                            let cooldown = cooldown.clone();
                            window
                                .spawn(cx, async move |cx| {
                                    cx.background_executor().timer(REFRESH_COOLDOWN).await;
                                    cooldown.set(false);
                                    cx.update(|window, _| window.refresh()).ok();
                                })
                                .detach();
                        }),
                )
            });
            let ready = !name.read(cx).value().trim().is_empty()
                && !phrase.read(cx).value().trim().is_empty();
            section
                .child(
                    h_flex().child(
                        crate::style::primary_button("settings-username-claim", cx)
                            .label(tr("settings.account.username_submit"))
                            .design_disabled(!ready, cx)
                            .on_click(move |_, window, cx| {
                                let typed = name.read(cx).value().trim().to_owned();
                                if typed.is_empty() || phrase.read(cx).value().trim().is_empty() {
                                    return;
                                }
                                // The phrase is taken (and cleared) only after both
                                // fields are non-empty. The name stays while the claim
                                // is refused before it is sent.
                                let secret = take(&phrase, window, cx);
                                let kind = IntentKind::ClaimUsername {
                                    account_id: account_id.clone(),
                                    name: typed,
                                    secret,
                                };
                                let answer = root
                                    .update(cx, |root, cx| root.submit_secret(kind, window, cx));
                                if answer.starts_with(SUBMITTED) {
                                    name.update(cx, |input, cx| input.set_value("", window, cx));
                                }
                            }),
                    ),
                )
                .children(refresh)
                .into_any_element()
        })
    };
    let privacy = {
        let store = context.store.clone();
        let sink = sink.clone();
        let unlocked = account.as_ref().is_some_and(|a| a.lock_state == LockState::Unlocked);
        SettingItem::render(move |_, _, cx: &mut App| {
            let handle = store.read(cx);
            let st = handle.store();
            let always_relay = st.call_always_relay();
            let enabled = always_relay.unwrap_or(false);
            let relay_sink = sink.clone();
            let reach = st.account_reach();
            let reach_open =
                reach.is_some_and(|r| r.mode == ramflux_desktop_core::AccountReachMode::Open);
            let reach_sink = sink.clone();
            design::section("account-privacy", tr("settings_ui.privacy"), cx)
                .child(
                    gpui_kit::component::v_flex()
                        .gap(space(1.))
                        .child(
                            Switch::new("account-privacy-always-relay")
                                .label(tr("settings.privacy.always_relay"))
                                .checked(enabled)
                                .disabled(!unlocked || always_relay.is_none())
                                .on_change(move |checked, window, cx| {
                                    relay_sink.emit(
                                        UiEventKind::CallAlwaysRelaySwitched {
                                            always_relay: *checked,
                                        },
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .child(design::help(tr("settings.privacy.always_relay_help"), cx)),
                )
                .child(
                    gpui_kit::component::v_flex()
                        .gap(space(1.))
                        .child(
                            Switch::new("account-privacy-open-reach")
                                .label(tr("dock.contacts.reach.open"))
                                .checked(reach_open)
                                .disabled(!unlocked || reach.is_none())
                                .on_change(move |checked, window, cx| {
                                    reach_sink.emit(
                                        UiEventKind::AccountReachSwitched { open: *checked },
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .child(design::help(
                            tr(if reach_open {
                                "dock.contacts.reach.open_on_help"
                            } else {
                                "dock.contacts.reach.open_help"
                            }),
                            cx,
                        )),
                )
                .into_any_element()
        })
    };
    SettingPage::new(tr("settings.section.account")).group(
        SettingGroup::new().item(current).item(rotation).item(claim).item(app_lock).item(privacy),
    )
}

/// The timeout choices of the app lock: the daemon's value, its label key
/// and the element id of its button.
const APP_LOCK_TIMEOUTS: [(u64, &str, &str); 5] = [
    (0, "settings.app_lock.immediately", "app-lock-timeout-0"),
    (60_000, "settings.app_lock.minute", "app-lock-timeout-60000"),
    (300_000, "settings.app_lock.minutes_5", "app-lock-timeout-300000"),
    (900_000, "settings.app_lock.minutes_15", "app-lock-timeout-900000"),
    (3_600_000, "settings.app_lock.hour", "app-lock-timeout-3600000"),
];

/// Settings · Account · App lock: the switch (off by default), the timeout
/// after which the app asks for the account code, the account code sheet the
/// daemon opens for a weakening, and the wait after wrong codes.
fn app_lock_item(
    context: &SectionContext,
    account: Option<AccountId>,
    inputs: &AccountInputs,
) -> SettingItem {
    let sink = context.sink(SettingsSection::Account);
    let store = context.store.clone();
    let root = context.root.clone();
    let code = inputs.app_lock_code.clone();
    let setup_next = inputs.next.clone();
    let setup_repeat = inputs.repeat.clone();
    let clock = inputs.code_clock.clone();
    let ticking = inputs.code_ticking.clone();
    SettingItem::render(move |_, window, cx: &mut App| {
        let Some(account_id) = account.clone() else { return h_flex().into_any_element() };
        let (lock, refusal, failure, sheet_open, has_stored, setup) = {
            let handle = store.read(cx);
            let entry = handle.entry_store();
            let failure = entry
                .failures()
                .iter()
                .rev()
                .find(|f| {
                    f.method == methods::APP_LOCK_CONFIGURE
                        || f.method == methods::APP_LOCK_LOCK
                        || f.method == methods::ACCOUNT_ROTATE_PASSPHRASE
                })
                .map(|f| f.message.clone());
            (
                entry.app_lock(&account_id).cloned(),
                entry.app_lock_refusal(&account_id),
                failure,
                entry.app_lock_sheet_open(&account_id),
                handle.has_stored_credential(&account_id),
                handle.app_lock_setup_for(&account_id),
            )
        };
        let sheet = sheet_open.then(|| code_sheet(&account_id, &code, &root, cx));
        let setup_card = lock
            .as_ref()
            .is_some_and(|l| !l.enabled && l.state != AppLockState::Unavailable)
            .then_some(setup)
            .flatten()
            .map(|(setup_timeout, in_flight)| {
                app_lock_setup_card(
                    &account_id,
                    setup_timeout,
                    in_flight,
                    [&setup_next, &setup_repeat],
                    &store,
                    cx,
                )
            });
        let section = design::section("account-app-lock", tr("settings.app_lock.title"), cx);
        let Some(lock) = lock else {
            return section
                .child(design::help(tr("settings.app_lock.loading"), cx))
                .into_any_element();
        };
        if lock.state == AppLockState::Unavailable {
            return section
                .child(design::help(tr("settings.app_lock.unavailable"), cx))
                .into_any_element();
        }
        let wait_ms = lock.code_retry_after_ms.map(|ms| remaining_ms(&clock, ms)).unwrap_or(0);
        let waiting = wait_ms > 0;
        let exhausted = lock.code_attempts_exhausted;
        if waiting && !ticking.get() {
            // The countdown is shown live: the window is drawn again each second.
            ticking.set(true);
            let ticking = ticking.clone();
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    ticking.set(false);
                    cx.update(|window, _| window.refresh()).ok();
                })
                .detach();
        }
        // Weakening (a switch off, a longer timeout) needs the code: none is
        // asked during a wait, after exhaustion, or while a sheet is open.
        let blocked = waiting || exhausted || sheet_open;
        let (enabled, current) = (lock.enabled, lock.timeout_ms);
        let switch_sink = sink.clone();
        let switch_id = account_id.clone();
        let switch_store = store.clone();
        let switch_next = setup_next.clone();
        let switch_repeat = setup_repeat.clone();
        let (now_sink, now_id) = (sink.clone(), account_id.clone());
        let timeouts = APP_LOCK_TIMEOUTS.iter().map(|&(ms, key, id)| {
            let (button_sink, button_id) = (sink.clone(), account_id.clone());
            let button = if ms == current {
                crate::style::primary_button(id, cx)
            } else {
                crate::style::secondary_button(id, cx)
            };
            let weakening = enabled && ms > current;
            button.label(tr(key)).design_disabled(!enabled || (weakening && blocked), cx).on_click(
                move |_, window, cx| {
                    button_sink.emit(
                        UiEventKind::AppLockConfigureRequested {
                            account_id: button_id.clone(),
                            enabled,
                            timeout_ms: ms,
                        },
                        window,
                        cx,
                    )
                },
            )
        });
        let switch_blocked = enabled && blocked;
        let section = section
            .child(
                Switch::new("app-lock-switch")
                    .label(tr("settings.app_lock.switch"))
                    .checked(enabled || setup_card.is_some())
                    .on_change(move |checked, window, cx| {
                        // Turning the lock off while it is blocked is not sent: the
                        // switch shows the state the daemon reports.
                        if switch_blocked && !*checked {
                            return;
                        }
                        if *checked && !enabled && has_stored {
                            let _ = take(&switch_next, window, cx);
                            let _ = take(&switch_repeat, window, cx);
                            switch_store.update(cx, |handle, cx| {
                                handle.open_app_lock_setup(switch_id.clone(), current, cx);
                            });
                            return;
                        }
                        switch_store.update(cx, |handle, cx| handle.cancel_app_lock_setup(cx));
                        switch_sink.emit(
                            UiEventKind::AppLockConfigureRequested {
                                account_id: switch_id.clone(),
                                enabled: *checked,
                                timeout_ms: current,
                            },
                            window,
                            cx,
                        )
                    }),
            )
            .child(design::help(tr("settings.app_lock.help"), cx))
            .children(setup_card)
            .child(h_flex().gap(space(2.)).children(timeouts))
            // The one manual lock: behind the app lock, only while it is on.
            .child(
                h_flex().child(
                    crate::style::secondary_button("app-lock-now", cx)
                        .label(tr("settings.app_lock.lock_now"))
                        .design_disabled(!enabled, cx)
                        .on_click(move |_, window, cx| {
                            if !enabled {
                                return;
                            }
                            now_sink.emit(
                                UiEventKind::AppLockNowPressed { account_id: now_id.clone() },
                                window,
                                cx,
                            )
                        }),
                ),
            )
            .children((!enabled).then(|| design::help(tr("settings.app_lock.lock_now_off"), cx)));
        let section = section.children(sheet);
        let line = match refusal {
            Some(AppLockCodeRefusal::Wrong) => Some(tr("entry.app_lock.wrong_code")),
            Some(AppLockCodeRefusal::TimedOut) => Some(tr("settings.app_lock.not_changed")),
            // A dismissed sheet is no error; a wait or exhaustion has its own line below.
            Some(
                AppLockCodeRefusal::Cancelled
                | AppLockCodeRefusal::RetryLater
                | AppLockCodeRefusal::Exhausted,
            )
            | None => None,
        };
        // One status line: the daemon's wait or exhaustion, else the code
        // refusal, else the failure mapped to a sentence (never its text).
        let status = if exhausted {
            Some(tr("settings.app_lock.code_exhausted"))
        } else if waiting {
            Some(tr_args("settings.app_lock.code_wait", &[("time", &countdown(wait_ms))]))
        } else if let Some(line) = line {
            Some(line)
        } else {
            failure.map(|message| {
                tr_args("settings.app_lock.failed", &[("reason", &i18n::backend_text(&message))])
            })
        };
        let section = section.children(status.map(|text| design::help(text, cx)));
        section.into_any_element()
    })
}

/// The wait left of a daemon wrong-code throttle, counted from the moment
/// this window first saw that value (the daemon's own figure, never a
/// restarted one).
pub(crate) fn remaining_ms(
    clock: &std::cell::Cell<Option<(u64, std::time::Instant)>>,
    ms: u64,
) -> u64 {
    let at = match clock.get() {
        Some((seen, at)) if seen == ms => at,
        _ => {
            let at = std::time::Instant::now();
            clock.set(Some((ms, at)));
            at
        }
    };
    ms.saturating_sub(u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX))
}

/// `mm:ss`, rounded up to the second.
pub(crate) fn countdown(ms: u64) -> String {
    let secs = ms.div_ceil(1_000);
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Inline form shown when enabling App Lock on an account that currently uses
/// an auto-generated OS-keychain code: lets the user choose a 6-digit App Lock
/// code so enabling App Lock never locks them out.
fn app_lock_setup_card(
    account_id: &AccountId,
    timeout_ms: u64,
    in_flight: bool,
    [next, repeat]: [&Entity<InputState>; 2],
    store: &Entity<crate::app::StoreHandle>,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    let typed = next.read(cx).value().to_string();
    let again = repeat.read(cx).value().to_string();
    let mismatch = !again.is_empty() && typed != again;
    let problem = (!typed.is_empty())
        .then(|| ramflux_desktop_core::check_account_code(&typed).err())
        .flatten();
    let ready = !typed.is_empty() && typed == again && problem.is_none() && !in_flight;

    let (cancel_store, cancel_next, cancel_repeat) = (store.clone(), next.clone(), repeat.clone());
    let (confirm_store, confirm_next, confirm_repeat, confirm_id) =
        (store.clone(), next.clone(), repeat.clone(), account_id.clone());

    design::section("account-app-lock-setup", tr("settings.app_lock.setup_title"), cx)
        .child(design::help(tr("settings.app_lock.setup_body"), cx))
        .child(super::presentation::field(
            tr("settings.account.next"),
            crate::secret_field::no_copy(
                Input::new(next)
                    .id("app-lock-setup-next")
                    .aria_label(tr("settings.account.next"))
                    .mask_toggle()
                    .large(),
            ),
            cx,
        ))
        .child(super::presentation::field(
            tr("settings.account.repeat"),
            crate::secret_field::no_copy(
                Input::new(repeat)
                    .id("app-lock-setup-repeat")
                    .aria_label(tr("settings.account.repeat"))
                    .mask_toggle()
                    .large(),
            ),
            cx,
        ))
        .children(problem.map(|problem| {
            let key = match problem {
                ramflux_desktop_core::AccountCodeProblem::NotSixDigits => {
                    "ceremony.code.not_six_digits"
                }
                ramflux_desktop_core::AccountCodeProblem::Trivial => "ceremony.code.trivial",
            };
            div()
                .id("app-lock-setup-problem")
                .role(gpui_kit::Role::Status)
                .text_size(gpui_kit::rems(
                    ramflux_desktop_navigation::palette(cx).size_secondary / 15.0,
                ))
                .text_color(ramflux_desktop_navigation::palette(cx).warning)
                .child(tr(key))
        }))
        .children(mismatch.then(|| {
            div()
                .id("app-lock-setup-mismatch")
                .role(gpui_kit::Role::Status)
                .text_size(gpui_kit::rems(
                    ramflux_desktop_navigation::palette(cx).size_secondary / 15.0,
                ))
                .text_color(ramflux_desktop_navigation::palette(cx).danger)
                .child(tr("settings.account.mismatch"))
        }))
        .child(
            h_flex()
                .justify_row_end()
                .gap(space(2.))
                .child(
                    crate::style::secondary_button("app-lock-setup-cancel", cx)
                        .label(tr("settings.app_lock.cancel"))
                        .design_disabled(in_flight, cx)
                        .on_click(move |_, window, cx| {
                            let _ = take(&cancel_next, window, cx);
                            let _ = take(&cancel_repeat, window, cx);
                            cancel_store.update(cx, |handle, cx| handle.cancel_app_lock_setup(cx));
                        }),
                )
                .child(
                    crate::style::primary_button("app-lock-setup-confirm", cx)
                        .label(tr("settings.app_lock.confirm"))
                        .loading(in_flight)
                        .design_disabled(!ready, cx)
                        .on_click(move |_, window, cx| {
                            let new_code = take(&confirm_next, window, cx);
                            let _ = take(&confirm_repeat, window, cx);
                            if ramflux_desktop_core::check_account_code(new_code.expose()).is_err()
                            {
                                return;
                            }
                            confirm_store.update(cx, |handle, cx| {
                                handle.submit_app_lock_setup_code(
                                    confirm_id.clone(),
                                    timeout_ms,
                                    new_code,
                                    cx,
                                );
                            });
                        }),
                ),
        )
        .into_any_element()
}

/// The account code sheet of an app lock change: a masked input and the two
/// answers. The code is taken at once when answered; cancelling sends an
/// empty answer, which refuses the prompt.
fn code_sheet(
    account_id: &AccountId,
    code: &Entity<InputState>,
    root: &Entity<crate::root::IntentRoot>,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    let (confirm_root, confirm_code, confirm_id) = (root.clone(), code.clone(), account_id.clone());
    let (cancel_root, cancel_code, cancel_id) = (root.clone(), code.clone(), account_id.clone());
    design::section("account-app-lock-code", tr("settings.app_lock.code_title"), cx)
        .child(design::help(tr("settings.app_lock.code_body"), cx))
        .child(crate::secret_field::no_copy(
            Input::new(code)
                .id("app-lock-code")
                .aria_label(tr("settings.app_lock.code"))
                .mask_toggle(),
        ))
        .child(
            h_flex()
                .justify_row_end()
                .gap(space(2.))
                .child(
                    crate::style::secondary_button("app-lock-code-cancel", cx)
                        .label(tr("settings.app_lock.cancel"))
                        .on_click(move |_, window, cx| {
                            let _ = take(&cancel_code, window, cx);
                            cancel_root.update(cx, |root, cx| {
                                root.submit_secret(
                                    IntentKind::AnswerAppLockCode {
                                        account_id: cancel_id.clone(),
                                        secret: SecretInput::new(String::new()),
                                    },
                                    window,
                                    cx,
                                )
                            });
                        }),
                )
                .child(
                    crate::style::primary_button("app-lock-code-confirm", cx)
                        .label(tr("settings.app_lock.confirm"))
                        .on_click(move |_, window, cx| {
                            let secret = take(&confirm_code, window, cx);
                            if secret.is_empty() {
                                return;
                            }
                            confirm_root.update(cx, |root, cx| {
                                root.submit_secret(
                                    IntentKind::AnswerAppLockCode {
                                        account_id: confirm_id.clone(),
                                        secret,
                                    },
                                    window,
                                    cx,
                                )
                            });
                        }),
                ),
        )
        .into_any_element()
}

/// Submits the typed account code for the open app lock sheet (Enter pressed).
pub(super) fn submit_app_lock_code(
    store: &Entity<crate::app::StoreHandle>,
    root: &Entity<crate::root::IntentRoot>,
    code: &Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(account_id) = store.read(cx).entry_store().app_lock_sheets().next().cloned() else {
        return;
    };
    let secret = take(code, window, cx);
    if secret.is_empty() {
        return;
    }
    root.update(cx, |root, cx| {
        root.submit_secret(IntentKind::AnswerAppLockCode { account_id, secret }, window, cx)
    });
}

/// Dismisses every open account code sheet when the window loses focus (see
/// [`refuse_app_lock_codes`]).
pub(super) fn dismiss_app_lock_codes(
    store: &Entity<crate::app::StoreHandle>,
    root: &Entity<crate::root::IntentRoot>,
    code: &Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    if window.is_window_active() {
        return;
    }
    refuse_app_lock_codes(store, root, code, window, cx);
}

/// Dismisses every open account code sheet now (the window lost focus, the
/// settings overlay closed, the lock or cover rose, or the account changed):
/// the typed code is cleared and every prompt is refused, so nothing typed
/// can be answered later from a sheet shown again.
pub(super) fn refuse_app_lock_codes(
    store: &Entity<crate::app::StoreHandle>,
    root: &Entity<crate::root::IntentRoot>,
    code: &Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    clear_code(code, window, cx);
    // The sheets live in the daemon session's store, where the configure runs.
    let accounts: Vec<AccountId> =
        store.read(cx).entry_store().app_lock_sheets().cloned().collect();
    for account_id in accounts {
        root.update(cx, |root, cx| {
            root.submit_secret(
                IntentKind::AnswerAppLockCode {
                    account_id,
                    secret: SecretInput::new(String::new()),
                },
                window,
                cx,
            )
        });
    }
}
