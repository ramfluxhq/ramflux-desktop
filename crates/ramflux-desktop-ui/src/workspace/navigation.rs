// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Workspace navigation reuses the existing feature and confirmation owners.

use super::{Workspace, context_stack::ListFilter};
use crate::actions::OpenSettings;
use crate::i18n::tr;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, IntoElement, TestSupportExt as _, Window, div, rems};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style as text_style};
use ramflux_desktop_navigation::theme;

/// Navigation selects projections/features, never a source or an account writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceRoute {
    /// Complete conversation list.
    Messages,
    /// Group conversations.
    Groups,
    /// Existing contacts feature.
    Contacts,
    /// Existing incoming-request feature; no implied acceptance.
    Strangers,
    /// The agent roster and the conversation with the chosen agent (04).
    Agents,
}

impl Workspace {
    /// Current navigation destination.
    pub fn route(&self) -> WorkspaceRoute {
        self.route
    }

    /// Routes through existing account-scoped feature owners. Every route
    /// change first cancels a pending confirmation, so it can never be confirmed
    /// after its reviewed facts left the screen.
    pub fn navigate(&mut self, route: WorkspaceRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.minimize_call_stage(cx);
        self.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
        self.route = route;
        let filter = match route {
            WorkspaceRoute::Groups => ListFilter::Groups,
            _ => ListFilter::Messages,
        };
        self.stack.update(cx, |stack, cx| stack.set_filter(filter, cx));
        self.list_visible = true;
        match route {
            WorkspaceRoute::Groups => {
                self.group_shown = false;
                let current = self.current.clone();
                self.mls.section.update(cx, |section, cx| {
                    section.set_selected(current, cx);
                    section.opened(window, cx);
                });
            }
            WorkspaceRoute::Contacts => {
                self.close_dock(window, cx);
                self.contact_directory.update(cx, |list, cx| list.focus_search(window, cx));
            }
            WorkspaceRoute::Strangers => {
                self.close_dock(window, cx);
                self.strangers.update(cx, |area, cx| area.focus_search(window, cx));
            }
            WorkspaceRoute::Agents => {
                let current = self.current.clone();
                let agent = current.as_ref().and_then(|id| {
                    let store = self.store.read(cx).store();
                    let context = store.context(id)?;
                    (context.kind == ramflux_desktop_core::ContextKind::Direct)
                        .then(|| {
                            ramflux_desktop_core::selectors::participants(store, id)
                                .into_iter()
                                .find(|p| p.kind == ramflux_desktop_core::ParticipantKind::Agent)
                                .map(|p| p.id.clone())
                        })
                        .flatten()
                });
                self.agent_roster.update(cx, |roster, cx| roster.set_selected(agent, cx));
                self.agent_roster.update(cx, |roster, cx| roster.focus_search(window, cx));
                if self.store.read(cx).is_live()
                    && self.store.read(cx).active_account().is_some()
                    && self.store.read(cx).store().agent_roster()
                        == ramflux_desktop_core::AgentRosterState::Loading
                {
                    self.store.update(cx, |store, cx| {
                        store.dispatch(
                            ramflux_desktop_core::Intent::human(
                                ramflux_desktop_core::IntentKind::AgentCatalogRefresh,
                            ),
                            cx,
                        );
                    });
                }
            }
            WorkspaceRoute::Messages => {
                self.close_dock(window, cx);
                self.stack.update(cx, |stack, cx| stack.focus_search(window, cx));
            }
        }
        cx.notify();
    }

    /// The list pane of the current route.
    pub(super) fn section_list(&self, _cx: &gpui_kit::App) -> AnyElement {
        match self.route {
            WorkspaceRoute::Groups => self.mls.section.clone().into_any_element(),
            WorkspaceRoute::Contacts => self.contact_directory.clone().into_any_element(),
            WorkspaceRoute::Strangers => self.strangers.clone().into_any_element(),
            WorkspaceRoute::Agents => self.agent_roster.clone().into_any_element(),
            WorkspaceRoute::Messages => self.stack.clone().into_any_element(),
        }
    }

    /// The detail pane of a route that has its own (contacts, strangers, a
    /// group directory with no group chosen yet); `None` shows the
    /// conversation workspace.
    pub(super) fn section_detail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.route {
            // Design board 07: the people table until a contact is chosen.
            WorkspaceRoute::Contacts if self.contact_profile.read(cx).participant().is_none() => {
                let people =
                    self.contact_directory.update(cx, |list, cx| list.detail(None, window, cx));
                // The account's own contact tools (my card, requests, the
                // auto-accept setting, invitations, blocked) sit beside the
                // people table, full height; the conversation's Profile panel
                // has none of them.
                Some(
                    ramflux_desktop_navigation::direction::h_flex()
                        .size_full()
                        .child(gpui_kit::div().flex_1().min_w_0().h_full().child(people))
                        .child(
                            gpui_kit::div()
                                .id("contacts-tools")
                                .flex_none()
                                .w(gpui_kit::rems(400.0 / 15.0))
                                .h_full()
                                .border_start_1()
                                .border_color(cx.theme().border)
                                .child(self.contacts.clone()),
                        )
                        .into_any_element(),
                )
            }
            WorkspaceRoute::Contacts => Some(self.contact_profile.clone().into_any_element()),
            WorkspaceRoute::Strangers => {
                Some(self.strangers.update(cx, |area, cx| area.detail(window, cx)))
            }
            WorkspaceRoute::Agents if self.agent_roster.read(cx).selected().is_none() => {
                Some(super::sections::directory::placeholder(
                    "agents-detail-empty",
                    tr("sections.agents.choose"),
                    tr("sections.agents.choose_help"),
                    cx,
                ))
            }
            WorkspaceRoute::Groups if !self.group_shown => {
                Some(super::sections::directory::placeholder(
                    "groups-detail-empty",
                    tr("sections.groups.choose"),
                    tr("sections.groups.choose_help"),
                    cx,
                ))
            }
            _ => None,
        }
    }

    /// Whether the rail item of `route` is the current one (the strangers
    /// area lives under contacts). When the built-in Notepad is open on
    /// `WorkspaceRoute::Messages`, `#nav-notepad` carries the active state.
    fn is_route_shown(&self, route: WorkspaceRoute) -> bool {
        if route == WorkspaceRoute::Messages
            && self.route == WorkspaceRoute::Messages
            && self.current.as_ref().is_some_and(ramflux_desktop_core::is_notepad_id)
        {
            return false;
        }
        self.route == route
            || (route == WorkspaceRoute::Contacts && self.route == WorkspaceRoute::Strangers)
    }

    pub(crate) fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.minimize_call_stage(cx);
        self.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
        self.list_visible = true;
        match self.route {
            WorkspaceRoute::Groups => {
                self.mls.section.update(cx, |section, cx| section.focus_search(window, cx));
            }
            WorkspaceRoute::Contacts => {
                self.contact_directory.update(cx, |list, cx| list.focus_search(window, cx));
            }
            WorkspaceRoute::Strangers => {
                self.strangers.update(cx, |area, cx| area.focus_search(window, cx));
            }
            WorkspaceRoute::Agents => {
                self.agent_roster.update(cx, |roster, cx| roster.focus_search(window, cx));
            }
            WorkspaceRoute::Messages => {
                self.stack.update(cx, |stack, cx| stack.focus_search(window, cx));
            }
        }
        cx.notify();
    }

    pub(super) fn navigation_rail(&self, cx: &mut Context<Self>) -> AnyElement {
        // Design board 02: monogram, Messages / Groups / Agents, a short
        // divider, Contacts, then Settings and the account at the
        // bottom. Items sit full-width inside the 80 px rail (72 x 52 px)
        // with a 20 px icon over a caption.
        let palette = ramflux_desktop_navigation::palette(cx);
        let settings_open = self.root.read(cx).host() == crate::root::ConfirmHost::Settings;
        let (dm_unread, groups_unread) = {
            let store = self.store.read(cx).store();
            let dm = store
                .contexts()
                .filter(|c| {
                    c.kind == ramflux_desktop_core::ContextKind::Direct
                        && !c.archived
                        && !c.hidden
                        && !c.muted
                })
                .fold(0u32, |acc, c| acc.saturating_add(c.unread));
            let groups = store
                .mls_groups()
                .into_iter()
                .filter(|g| {
                    !g.archived
                        && !g.hidden
                        && g.push != ramflux_desktop_core::mls_group::PushSetting::None
                        && !store
                            .context(&ramflux_desktop_core::mls_group::context_id(&g.group_id))
                            .is_some_and(|c| c.archived || c.hidden || c.muted)
                })
                .fold(0u32, |acc, g| acc.saturating_add(g.unread));
            (dm, groups)
        };
        let item = |id: &'static str,
                    key: &'static str,
                    icon: IconName,
                    route: WorkspaceRoute,
                    unread: u32| {
            let shown = !settings_open && self.is_route_shown(route);
            rail_item_with_unread(id, key, icon, shown, unread, cx).toggled(shown).on_click(
                cx.listener(move |this, _, window, cx| {
                    // A section chosen from the rail replaces settings.
                    if settings_open {
                        window.dispatch_action(Box::new(crate::actions::CloseSettings), cx);
                    }
                    this.navigate(route, window, cx)
                }),
            )
        };
        let agents =
            item("nav-agents", "navigation.agents", IconName::Bot, WorkspaceRoute::Agents, 0);
        let notepad_selected = !settings_open
            && self.route == WorkspaceRoute::Messages
            && self.current.as_ref().is_some_and(ramflux_desktop_core::is_notepad_id);
        let notepad = rail_item_with_custom_icon(
            "nav-notepad",
            tr("notepad.title"),
            crate::assets::notepad_svg(
                RAIL_ICON_PX,
                if notepad_selected { crate::style::active_accent(cx) } else { palette.secondary },
            ),
            notepad_selected,
            cx,
        )
        .toggled(notepad_selected)
        .on_click(cx.listener(move |this, _, window, cx| {
            if settings_open {
                window.dispatch_action(Box::new(crate::actions::CloseSettings), cx);
            }
            this.open_notepad(window, cx);
        }));
        let account = self.store.read(cx);
        let active = account.active_account().and_then(|id| account.store().account(id));
        // The active account by its display name ("Account" when it has
        // none), never by its id.
        let initial = active.map_or_else(
            || "?".into(),
            |a| ramflux_desktop_navigation::row::initial(&crate::entry::display_name(Some(a))),
        );
        // The button names the active account, not only "Current identity".
        let account_name = active.map_or_else(
            || tr("status.account.current"),
            |a| {
                crate::i18n::tr_args(
                    "status.account.current_named",
                    &[(
                        "name",
                        &ramflux_desktop_navigation::row::list_text(&crate::entry::display_name(
                            Some(a),
                        )),
                    )],
                )
            },
        );
        v_flex()
            .id("navigation-rail")
            .test_support()
            .h_full()
            .w(rems(theme::RAIL_REM))
            .flex_none()
            .items_center()
            .gap(space(3.))
            .px(space(RAIL_PAD_STEPS))
            .pt(rems(20.0 / 15.0))
            .pb(rems(20.0 / 15.0))
            .bg(theme::colors(cx).rail)
            // macOS draws its traffic lights here (design: a 52 × 12 reserve
            // at the top of the rail, the monogram below it).
            .when(cfg!(target_os = "macos"), |rail| rail.child(div().h(rems(12.0 / 15.0))))
            .child(
                div()
                    .h(rems(34.0 / 15.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(rems(palette.size_page / 15.0))
                    .font_semibold()
                    .child(tr("app.mark")),
            )
            // The section items scroll when the window is too short for the
            // whole rail, so Edit, Settings and the account stay reachable.
            .child(
                v_flex()
                    .id("navigation-rail-items")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .gap(space(3.))
                    .overflow_y_scroll()
                    .child(item(
                        "nav-messages",
                        "navigation.messages",
                        IconName::MessagesSquare,
                        WorkspaceRoute::Messages,
                        dm_unread,
                    ))
                    .child(item(
                        "nav-groups",
                        "navigation.groups",
                        IconName::Users,
                        WorkspaceRoute::Groups,
                        groups_unread,
                    ))
                    .child(agents)
                    .child(notepad)
                    .child(
                        div()
                            .id("navigation-divider")
                            .py(rems(4.0 / 15.0))
                            .child(div().w(rems(24.0 / 15.0)).h(gpui_kit::px(1.)).bg(palette.line)),
                    )
                    .child(item(
                        "nav-contacts",
                        "navigation.contacts",
                        IconName::Contact,
                        WorkspaceRoute::Contacts,
                        0,
                    )),
            )
            .child({
                let accent = crate::style::active_accent(cx);
                Button::new("nav-settings")
                    .custom(crate::style::rail_button_variant(settings_open, cx))
                    .small()
                    .w_full()
                    .h(rems(40.0 / 15.0))
                    .rounded(gpui_kit::px(palette.radius_md))
                    .border_1()
                    .border_color(crate::style::rail_button_border(settings_open, cx))
                    .selected(settings_open)
                    .toggled(settings_open)
                    .child(
                        Icon::new(IconName::Settings)
                            .with_size(gpui_kit::px(20.))
                            .text_color(if settings_open { accent } else { palette.secondary }),
                    )
                    .accessibility_label(tr("settings.title"))
                    .tooltip(tr("settings.title"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
            })
            .child({
                // Design B01: the avatar opens the identity popover (switch
                // account; no lock, see `identity_popover`).
                let store = self.store.downgrade();
                let own_avatar = self.store.read(cx).store().own_avatar().local_path.clone();
                gpui_kit::component::popover::Popover::new("identity-popover")
                    .anchor(gpui_kit::Anchor::BottomLeft)
                    .trigger(
                        Button::new("nav-account")
                            .ghost()
                            .p_0()
                            .size(rems(40.0 / 15.0))
                            .rounded(gpui_kit::px(palette.radius_full))
                            .accessibility_label(account_name.clone())
                            .tooltip(account_name)
                            .child(crate::avatar::avatar_with_image(
                                initial,
                                ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                                own_avatar.as_deref(),
                                palette,
                            )),
                    )
                    .content(move |_, _, cx| identity_popover(&store, cx).into_any_element())
            })
            .into_any_element()
    }
}

/// A rail item (design `Navigation item`, boards 00B and 02): 52 px tall and
/// full-width inside the rail's 4 px horizontal inset (72 px button inside the
/// 80 px rail), with a 20 px icon over its caption in the caption style and
/// `rf-selected` when active. Overlong captions truncate with an ellipsis while
/// the tooltip carries the full name.
pub fn rail_item(
    id: &'static str,
    key: &'static str,
    icon: IconName,
    selected: bool,
    cx: &gpui_kit::App,
) -> Button {
    rail_item_with_unread(id, key, icon, selected, 0, cx)
}

/// Formats a rail unread badge label, capping large counts at `99+`.
pub(crate) fn format_unread_badge(unread: u32) -> String {
    if unread > 99 { "99+".to_owned() } else { unread.to_string() }
}

/// A rail item with an optional high-contrast unread badge pill when `unread > 0`.
pub fn rail_item_with_unread(
    id: &'static str,
    key: &'static str,
    icon: IconName,
    selected: bool,
    unread: u32,
    cx: &gpui_kit::App,
) -> Button {
    rail_item_with_label(id, tr(key), icon, selected, unread, cx)
}

/// Builds a rail item button with an explicit visible caption.
pub fn rail_item_with_label(
    id: &'static str,
    label: gpui_kit::SharedString,
    icon: IconName,
    selected: bool,
    unread: u32,
    cx: &gpui_kit::App,
) -> Button {
    let palette = ramflux_desktop_navigation::palette(cx);
    let accent = crate::style::active_accent(cx);
    let fg = if selected { accent } else { palette.secondary };
    let spoken = if unread > 0 {
        crate::i18n::join(
            &label,
            &crate::i18n::tr_args("stack.unread", &[("count", &unread.to_string())]),
        )
    } else {
        label.clone()
    };
    Button::new(id)
        .custom(crate::style::rail_button_variant(selected, cx))
        .small()
        .relative()
        .p_0()
        .w_full()
        .h(design_px(RAIL_ITEM_PX))
        .rounded(gpui_kit::px(palette.radius_md))
        .border_1()
        .border_color(crate::style::rail_button_border(selected, cx))
        .selected(selected)
        .accessibility_label(spoken.clone())
        .tooltip(spoken)
        .when(unread > 0, |btn| {
            let badge_text = format_unread_badge(unread);
            btn.child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id}-badge")))
                    .test_support()
                    .aria_label(crate::i18n::tr_args(
                        "stack.unread",
                        &[("count", &unread.to_string())],
                    ))
                    .absolute()
                    .top(design_px(2.0))
                    .inset_end(design_px(2.0))
                    .min_w(design_px(18.0))
                    .h(design_px(16.0))
                    .px(design_px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(gpui_kit::px(palette.radius_full))
                    .border_1()
                    .border_color(palette.rail)
                    .bg(palette.badge)
                    .text_color(palette.on_badge)
                    .text_size(rems(palette.size_caption / 15.0))
                    .font_bold()
                    .child(badge_text),
            )
        })
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(space(1.))
                .child(Icon::new(icon).with_size(gpui_kit::px(RAIL_ICON_PX)).text_color(fg))
                .child(
                    // Stay strictly inside the button's inner width (70 px
                    // inside the 72 px button / 80 px rail) with 2 px
                    // horizontal inset (66 px text box) so active Semibold
                    // captions fit with clear breathing margin and zero edge
                    // clipping.
                    div()
                        .id(gpui_kit::SharedString::from(format!("{id}-label")))
                        .test_support()
                        .w_full()
                        .min_w_0()
                        .px(design_px(RAIL_LABEL_INSET_PX))
                        .text_center()
                        .truncate()
                        .design_text(if selected {
                            text_style::caption().weight(gpui_kit::FontWeight::SEMIBOLD)
                        } else {
                            text_style::caption()
                        })
                        .text_color(fg)
                        .child(label),
                ),
        )
}

/// Builds a rail item button with an authored custom SVG element (`20 px`).
pub fn rail_item_with_custom_icon(
    id: &'static str,
    label: gpui_kit::SharedString,
    icon_el: impl IntoElement,
    selected: bool,
    cx: &gpui_kit::App,
) -> Button {
    let palette = ramflux_desktop_navigation::palette(cx);
    let accent = crate::style::active_accent(cx);
    let fg = if selected { accent } else { palette.secondary };
    Button::new(id)
        .custom(crate::style::rail_button_variant(selected, cx))
        .small()
        .relative()
        .p_0()
        .w_full()
        .h(design_px(RAIL_ITEM_PX))
        .rounded(gpui_kit::px(palette.radius_md))
        .border_1()
        .border_color(crate::style::rail_button_border(selected, cx))
        .selected(selected)
        .accessibility_label(label.clone())
        .tooltip(label.clone())
        .child(
            v_flex().w_full().min_w_0().items_center().gap(space(1.)).child(icon_el).child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id}-label")))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .px(design_px(RAIL_LABEL_INSET_PX))
                    .text_center()
                    .truncate()
                    .design_text(if selected {
                        text_style::caption().weight(gpui_kit::FontWeight::SEMIBOLD)
                    } else {
                        text_style::caption()
                    })
                    .text_color(fg)
                    .child(label),
            ),
        )
}

/// Horizontal padding steps (on the 4 px grid) on each side of the rail.
pub const RAIL_PAD_STEPS: f32 = 1.0;
/// Border width on each side of a rail item button (design px).
pub const RAIL_BORDER_PX: f32 = 1.0;
/// Horizontal inset on each side of a rail item's caption box (design px).
pub const RAIL_LABEL_INSET_PX: f32 = 2.0;
/// Inner text width available to a rail caption at 1x scale (design px).
pub const RAIL_LABEL_INNER_PX: f32 = ramflux_desktop_navigation::geometry::RAIL
    - 2.0 * (RAIL_PAD_STEPS * ramflux_desktop_navigation::scale::STEP_PX)
    - 2.0 * RAIL_BORDER_PX
    - 2.0 * RAIL_LABEL_INSET_PX;
/// A rail item's height.
const RAIL_ITEM_PX: f32 = 52.0;
/// A rail item's icon.
const RAIL_ICON_PX: f32 = 20.0;

/// The identity popover (design B01): every account of this window with
/// its kind and state (and what needs the user there), "Current" on the
/// shown one and "Switch" on the others. There is no lock here: the one
/// manual lock is "Lock now" in Settings › App lock (D-6, one lock concept).
/// The short id line of an account row in the switcher (lead decision 13):
/// the picker's and the lock page's format, so two accounts with the same
/// name, or none, can be told apart. The scenario's implicit local account
/// has no id to show.
fn identity_short_id(
    id: &ramflux_desktop_core::AccountId,
    cx: &gpui_kit::App,
) -> Option<AnyElement> {
    if id.as_str() == crate::app::LOCAL_ACCOUNT {
        return None;
    }
    let palette = ramflux_desktop_navigation::palette(cx);
    let short = gpui_kit::SharedString::from(crate::ids::short_id(id.as_str()));
    Some(
        div()
            .id(gpui_kit::SharedString::from(format!("identity-short-{id}")))
            .test_support()
            .aria_label(short.clone())
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(rems(palette.size_meta / 15.0))
            .text_color(palette.secondary)
            .child(short)
            .into_any_element(),
    )
}

fn identity_popover(
    store: &gpui_kit::WeakEntity<crate::app::StoreHandle>,
    cx: &mut Context<gpui_kit::component::popover::PopoverState>,
) -> AnyElement {
    use gpui_kit::DismissEvent;
    let palette = ramflux_desktop_navigation::palette(cx);
    let rem = |px: f32| rems(px / 15.0);
    let Some(handle) = store.upgrade() else { return v_flex().into_any_element() };
    let rows = {
        let handle = handle.read(cx);
        let active = handle.active_account().cloned();
        let rows: Vec<_> = handle
            .accounts()
            .map(|id| {
                let account = handle.store().account(id);
                // The display name of the slot's own record, else "Account":
                // never the id (D-1).
                let record = handle
                    .account_store(id)
                    .and_then(|store| store.account(id).or_else(|| store.accounts().next()));
                let name = match record {
                    Some(record) => crate::entry::display_name(Some(record)).to_string(),
                    None if id.as_str() == crate::app::LOCAL_ACCOUNT => {
                        tr("status.account.local").to_string()
                    }
                    None => crate::entry::display_name(None).to_string(),
                };
                let detail = account.map_or_else(
                    || tr("status.account.local_detail"),
                    |a| crate::i18n::account_kind(a.kind),
                );
                let username_store = handle.account_store(id).unwrap_or_else(|| handle.store());
                let username = match username_store.username() {
                    Some(ramflux_desktop_core::UsernameStatus::Known(Some(u))) => {
                        Some(gpui_kit::SharedString::from(format!("@{u}")))
                    }
                    _ => None,
                };
                (
                    id.clone(),
                    name,
                    detail,
                    username,
                    active.as_ref() == Some(id),
                    handle.needs_me_count(id),
                )
            })
            .collect();
        rows
    };
    // Lead decision 10.17 row 3: every closed person account (session
    // closed, or held by its app lock) is listed as locked, and opens its own
    // lock page; nothing of it (counts, previews) is shown.
    let (closed, held_sessions): (
        Vec<(ramflux_desktop_core::AccountId, String, gpui_kit::SharedString)>,
        Vec<ramflux_desktop_core::AccountId>,
    ) = {
        let handle = handle.read(cx);
        let locks = handle.entry_store();
        let closed = locks
            .accounts()
            .filter(|a| crate::route::closed(locks, a))
            .map(|a| {
                let detail = crate::i18n::join(
                    &crate::i18n::account_kind(a.kind),
                    &tr("entry.account.locked"),
                );
                (a.id.clone(), crate::entry::display_name(Some(a)).to_string(), detail)
            })
            .collect::<Vec<_>>();
        let held = closed.iter().map(|(id, _, _)| id.clone()).collect();
        (closed, held)
    };
    let rows: Vec<_> = rows.into_iter().filter(|(id, ..)| !held_sessions.contains(id)).collect();
    v_flex()
        .id("identity-menu")
        .test_support()
        .w(rem(300.0))
        .gap(space(1.))
        .child(
            h_flex()
                .px(space(1.))
                .pb(space(1.))
                .text_size(rem(palette.size_secondary))
                .text_color(palette.secondary)
                .child(div().flex_1().child(tr("status.account.current")))
                .child(
                    div()
                        .id("identity-info")
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tr("status.account.info"))
                                .build(window, cx)
                        })
                        .child(Icon::new(IconName::Info).small()),
                ),
        )
        .children(rows.into_iter().map(|(id, name, detail, username, current, count)| {
            let target = id.clone();
            let store = store.clone();
            let spoken = if count > 0 {
                crate::i18n::join(
                    &ramflux_desktop_navigation::row::list_text(&name),
                    &crate::i18n::tr_args("status.needs_me", &[("count", &count.to_string())]),
                )
            } else {
                ramflux_desktop_navigation::row::list_text(&name)
            };
            h_flex()
                .id(gpui_kit::SharedString::from(format!("identity-{id}")))
                .test_support()
                .aria_label(spoken)
                .gap(space(3.))
                .px(space(1.))
                .py(space(2.))
                .border_b_1()
                .border_color(palette.line)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(rem(palette.size_body))
                                .font_medium()
                                .child(ramflux_desktop_navigation::row::list_text(&name)),
                        )
                        .children(username.map(|handle| {
                            let copy_value = handle.to_string();
                            h_flex()
                                .gap(space(1.))
                                .items_center()
                                .child(
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "identity-username-{id}"
                                        )))
                                        .test_support()
                                        .text_size(rem(palette.size_secondary))
                                        .text_color(palette.secondary)
                                        .truncate()
                                        .child(handle),
                                )
                                .child(
                                    Button::new(gpui_kit::SharedString::from(format!(
                                        "identity-copy-username-{id}"
                                    )))
                                    .ghost()
                                    .small()
                                    .icon(IconName::Copy)
                                    .accessibility_label(tr("settings.account.username_copy"))
                                    .tooltip(tr("settings.account.username_copy"))
                                    .on_click(cx.listener(
                                        move |_, _, _, cx| {
                                            cx.write_to_clipboard(
                                                gpui_kit::ClipboardItem::new_string(
                                                    copy_value.clone(),
                                                ),
                                            );
                                            cx.emit(DismissEvent);
                                        },
                                    )),
                                )
                        }))
                        .children(identity_short_id(&id, cx))
                        .child(
                            div()
                                .text_size(rem(palette.size_secondary))
                                .text_color(palette.secondary)
                                .child(if count > 0 {
                                    crate::i18n::join(
                                        &detail,
                                        &crate::i18n::tr_args(
                                            "status.needs_me",
                                            &[("count", &count.to_string())],
                                        ),
                                    )
                                } else {
                                    detail
                                }),
                        ),
                )
                .when(current, |row| {
                    row.child(
                        div()
                            .px(space(2.))
                            .py(rem(4.0))
                            .rounded(rem(palette.radius_chip))
                            .bg(palette.surface)
                            .text_size(rem(palette.size_meta))
                            .child(tr("settings.account.current_chip")),
                    )
                })
                .when(!current, |row| {
                    row.child(
                        crate::style::secondary_button(
                            gpui_kit::SharedString::from(format!("identity-switch-{id}")),
                            cx,
                        )
                        .label(tr("status.account.switch"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            store
                                .update(cx, |store, cx| store.set_active_account(&target, cx))
                                .ok();
                            cx.emit(DismissEvent);
                        })),
                    )
                })
        }))
        .children(closed.into_iter().map(|(id, name, detail)| {
            let store = store.clone();
            let target = id.clone();
            h_flex()
                .id(gpui_kit::SharedString::from(format!("identity-{id}")))
                .test_support()
                .aria_label(crate::i18n::join(
                    &ramflux_desktop_navigation::row::list_text(&name),
                    &detail,
                ))
                .gap(space(3.))
                .px(space(1.))
                .py(space(2.))
                .border_b_1()
                .border_color(palette.line)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(rem(palette.size_body))
                                .font_medium()
                                .child(ramflux_desktop_navigation::row::list_text(&name)),
                        )
                        .children(identity_short_id(&id, cx))
                        .child(
                            div()
                                .text_size(rem(palette.size_secondary))
                                .text_color(palette.secondary)
                                .child(detail),
                        ),
                )
                .child(
                    crate::style::secondary_button(
                        gpui_kit::SharedString::from(format!("identity-unlock-{id}")),
                        cx,
                    )
                    .label(tr("entry.account.unlock"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let request = crate::route::AccountsRequest::Unlock(target.clone());
                        store.update(cx, |store, cx| store.request_accounts(request, cx)).ok();
                        cx.emit(DismissEvent);
                    })),
                )
        }))
        .child({
            let store = store.clone();
            h_flex().pt(space(1.)).child(
                crate::style::secondary_button("identity-add-account", cx)
                    .label(tr("entry.accounts.add"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let request = crate::route::AccountsRequest::Add;
                        store.update(cx, |store, cx| store.request_accounts(request, cx)).ok();
                        cx.emit(DismissEvent);
                    })),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        RAIL_BORDER_PX, RAIL_LABEL_INNER_PX, RAIL_LABEL_INSET_PX, RAIL_PAD_STEPS,
        format_unread_badge,
    };

    #[test]
    fn rail_unread_badge_caps_at_ninety_nine_plus() {
        assert_eq!(format_unread_badge(1), "1");
        assert_eq!(format_unread_badge(99), "99");
        assert_eq!(format_unread_badge(100), "99+");
        assert_eq!(format_unread_badge(u32::MAX), "99+");
    }

    #[test]
    fn rail_geometry_gives_clear_breathing_room_for_active_captions() {
        let rail = ramflux_desktop_navigation::geometry::RAIL;
        let pad = RAIL_PAD_STEPS * ramflux_desktop_navigation::scale::STEP_PX;
        let button = rail - 2.0 * pad;
        let inner = button - 2.0 * RAIL_BORDER_PX - 2.0 * RAIL_LABEL_INSET_PX;
        assert!((rail - 80.0).abs() < f32::EPSILON, "rail width updated to 80 px: {rail}");
        assert!((RAIL_LABEL_INNER_PX - inner).abs() < f32::EPSILON);
        assert!(
            (RAIL_LABEL_INNER_PX - 66.0).abs() < f32::EPSILON,
            "inner label width must be 66 px (got {RAIL_LABEL_INNER_PX})"
        );
        // Active Semibold 11 px "Messages" reaches ~54.7 px in SF Pro / 52.8 px
        // in 0.6em monospace test metrics / 48.4 px in Hanken Grotesk; even the
        // widest font leaves >= 4 px breathing margin on each side (>= 8 px total).
        let worst_en_semibold_px = 55.0;
        assert!(
            RAIL_LABEL_INNER_PX - worst_en_semibold_px >= 8.0,
            "English rail labels need >= 4 px each side (>= 8 px total): inner={RAIL_LABEL_INNER_PX}"
        );
        // Negative control: the prior 68 px rail yielded only 54 px inner width,
        // which failed the 8 px breathing budget and clipped 55 px SF Pro text.
        let legacy_inner = 68.0 - 2.0 * pad - 2.0 * RAIL_BORDER_PX - 2.0 * RAIL_LABEL_INSET_PX;
        assert!(legacy_inner < worst_en_semibold_px);
    }
}
