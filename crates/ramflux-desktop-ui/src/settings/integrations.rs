// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · MCP and A2I (view-only): registered MCP servers with their
//! tools and health, and pending A2I control events. Registration, tool
//! calls and acknowledgements stay in the command line by design.

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, div};
use ramflux_desktop_core::Integrations;
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::{SectionContext, note};
use crate::i18n::tr;
use crate::ids::domain_id;

/// The integrations section.
pub fn page(context: &SectionContext, cx: &App) -> SettingPage {
    let integrations: Integrations = context.store.read(cx).store().integrations().clone();
    let servers = integrations.mcp_servers.clone();
    let mcp = SettingItem::render(move |_, _, cx: &mut App| {
        if servers.is_empty() {
            return note("settings.integrations.no_servers", cx);
        }
        v_flex()
            .id("settings-mcp")
            .gap(space(2.))
            .children(servers.iter().map(|server| {
                h_flex()
                    .id(domain_id("mcp", &server.name))
                    .gap(space(2.))
                    .child(
                        div().text_size(text_secondary()).font_medium().child(server.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(crate::i18n::list(&server.tools)),
                    )
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(match server.healthy {
                                Some(true) => cx.theme().success,
                                Some(false) => cx.theme().danger,
                                None => cx.theme().muted_foreground,
                            })
                            .child(tr(match server.healthy {
                                Some(true) => "settings.integrations.healthy",
                                Some(false) => "settings.integrations.unhealthy",
                                None => "settings.integrations.not_checked",
                            })),
                    )
            }))
            .into_any_element()
    });
    let pending = integrations.a2i_pending.clone();
    let a2i = SettingItem::render(move |_, _, cx: &mut App| {
        if pending.is_empty() {
            return note("settings.integrations.no_a2i", cx);
        }
        v_flex()
            .id("settings-a2i")
            .gap(space(1.))
            .children(pending.iter().map(|item| {
                h_flex()
                    .gap(space(2.))
                    .text_size(text_secondary())
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(text_caption())
                            .text_ltr()
                            .child(crate::i18n::bidi::ltr(&item.id)),
                    )
                    .child(div().child(item.summary.clone()))
            }))
            .into_any_element()
    });
    let readonly = SettingItem::render(|_, _, cx: &mut App| note("settings.readonly", cx));
    SettingPage::new(tr("settings.section.integrations"))
        .group(SettingGroup::new().item(readonly))
        .group(SettingGroup::new().title(tr("settings.integrations.mcp")).item(mcp))
        .group(SettingGroup::new().title(tr("settings.integrations.a2i")).item(a2i))
}
