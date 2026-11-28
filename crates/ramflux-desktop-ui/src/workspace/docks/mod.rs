// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Summoned tools: the dock rail and the right-dock panels.
//!
//! A tool opens when summoned from the rail or the command palette. A
//! summoned tool closes again when the user moves to another context; a
//! pinned tool stays open and reopens on the next launch, and the whole dock
//! layout persists under a schema version ([`prefs`], [`layout`]).
//! Every panel shares one frame ([`DockToolPanel`]: title, pin toggle) around
//! its content view:
//!
//! - [`objects`]: transfers in a table, with their actions.
//! - [`contacts`]: contacts, request and safety state, verification.
//! - [`members`]: members and roles of the current group, governance.
//! - [`approvals`]: pending grants, grants, standing approvals, audit.
//! - [`profile`]: the open conversation's peer, with the evidence as
//!   "Technical details".
//! - [`evidence`]: read-only protocol evidence for the current context.

pub mod approvals;
pub mod contacts;
pub mod evidence;
pub mod layout;
pub mod members;
pub mod objects;
pub mod prefs;
pub mod profile;

use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use std::rc::Rc;

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyView, App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    Role, SharedString, Window, div,
};
use ramflux_desktop_core::{
    Context as ConversationContext, ContextKind, ParticipantKind, Store, selectors,
};
use ramflux_desktop_navigation::direction::h_flex;
use serde::{Deserialize, Serialize};

use crate::actions::{
    CloseDock, DOCK_CONTEXT, ToggleApprovalsDock, ToggleContactsDock, ToggleEvidenceDock,
    ToggleMembersDock, ToggleObjectsDock,
};
use crate::i18n::tr;

/// One summonable tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DockTool {
    /// Objects and transfers.
    Objects,
    /// Contacts.
    Contacts,
    /// Members of the current context.
    Members,
    /// Approvals and grants.
    Approvals,
    /// Security and audit evidence.
    Evidence,
}

impl DockTool {
    /// Every tool in rail order.
    pub const ALL: [Self; 5] =
        [Self::Objects, Self::Contacts, Self::Members, Self::Approvals, Self::Evidence];

    /// The tools the conversation header offers for `context`, in rail
    /// order: Files; Profile in a direct conversation; Members in a group;
    /// Approvals when there is something to approve or an agent takes part.
    /// Evidence has no rail entry: its content is the Profile panel's
    /// "Technical details".
    pub fn rail(store: &Store, context: Option<&ConversationContext>) -> Vec<Self> {
        let Some(context) = context else { return Vec::new() };
        let agent_present = selectors::participants(store, &context.id)
            .into_iter()
            .any(|p| p.kind == ParticipantKind::Agent);
        // Only approvals of this conversation count: a grant presented in
        // it, or an agent's approval asked in it (D-14).
        let approvals = agent_present
            || store
                .grants()
                .any(|grant| store.grant_presenters(&grant.id).any(|m| m.context_id == context.id))
            || store.agent_approvals().iter().any(|a| a.conversation_id == context.id.as_str());
        let direct = context.kind == ContextKind::Direct;
        let group = context.kind == ContextKind::Group;
        Self::ALL
            .into_iter()
            .filter(|tool| match tool {
                Self::Objects => true,
                Self::Contacts => direct,
                Self::Members => group,
                Self::Approvals => approvals,
                Self::Evidence => false,
            })
            .collect()
    }

    /// Stable id fragment, used for element ids, scopes and persisted layouts.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Objects => "objects",
            Self::Contacts => "contacts",
            Self::Members => "members",
            Self::Approvals => "approvals",
            Self::Evidence => "evidence",
        }
    }

    /// Dock engine panel name, used in persisted layouts.
    pub const fn panel_name(self) -> &'static str {
        match self {
            Self::Objects => "ObjectsPanel",
            Self::Contacts => "ContactsPanel",
            Self::Members => "MembersPanel",
            Self::Approvals => "ApprovalsPanel",
            Self::Evidence => "EvidencePanel",
        }
    }

    /// Scope name of the tool's panel level in the bubbling path.
    pub fn scope_name(self) -> String {
        format!("dock.{}", self.key())
    }

    /// Display name.
    pub fn title(self) -> SharedString {
        tr(match self {
            Self::Objects => "dock.title.objects",
            Self::Contacts => "dock.title.contacts",
            Self::Members => "dock.title.members",
            Self::Approvals => "dock.title.approvals",
            Self::Evidence => "dock.title.evidence",
        })
    }

    /// The keyboard command that opens or closes the tool.
    pub fn toggle_action(self) -> Box<dyn gpui_kit::Action> {
        match self {
            Self::Objects => Box::new(ToggleObjectsDock),
            Self::Contacts => Box::new(ToggleContactsDock),
            Self::Members => Box::new(ToggleMembersDock),
            Self::Approvals => Box::new(ToggleApprovalsDock),
            Self::Evidence => Box::new(ToggleEvidenceDock),
        }
    }

    /// Rail icon.
    pub fn icon(self) -> gpui_kit::assets::IconName {
        use gpui_kit::assets::IconName as Catalog;
        // Design H01–H05: folder, user, users, circle-check, scroll-text.
        match self {
            Self::Objects => Catalog::Folder,
            Self::Contacts => Catalog::User,
            Self::Members => Catalog::Users,
            Self::Approvals => Catalog::CircleCheck,
            Self::Evidence => Catalog::ScrollText,
        }
    }
}

/// Reported by a dock panel frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockToolEvent {
    /// The user pinned or unpinned the tool.
    PinToggled(DockTool),
    /// The user asked (Escape) to close the dock that has focus.
    CloseRequested(DockTool),
}

/// The shared dock panel frame around one tool's content view.
pub struct DockToolPanel {
    tool: DockTool,
    content: AnyView,
    pinned: bool,
    /// The open tool: only it is drawn, so the dock shows one panel with its
    /// own header and tabs (design H01) and no tab strip of its own.
    shown: bool,
    /// The tools the open conversation offers (the tabs under the title).
    rail: Vec<DockTool>,
    focus_handle: FocusHandle,
}

impl DockToolPanel {
    /// A panel for `tool` showing `content`.
    pub fn new(tool: DockTool, content: AnyView, cx: &mut Context<Self>) -> Self {
        Self {
            tool,
            content,
            pinned: false,
            shown: false,
            rail: DockTool::ALL.to_vec(),
            focus_handle: cx.focus_handle(),
        }
    }

    fn close(&mut self, _: &CloseDock, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DockToolEvent::CloseRequested(self.tool));
    }

    /// The tool shown.
    pub fn tool(&self) -> DockTool {
        self.tool
    }

    /// Marks whether this tool is the open one.
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    /// Sets the tools the tabs offer.
    pub fn set_rail(&mut self, rail: Vec<DockTool>) {
        self.rail = rail;
    }

    /// Marks the tool pinned (stays open, restored on launch).
    pub fn set_pinned(&mut self, pinned: bool, cx: &mut Context<Self>) {
        if self.pinned != pinned {
            self.pinned = pinned;
            cx.notify();
        }
    }
}

impl EventEmitter<PanelEvent> for DockToolPanel {}
impl EventEmitter<DockToolEvent> for DockToolPanel {}

impl Focusable for DockToolPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for DockToolPanel {
    fn panel_name(&self) -> &'static str {
        self.tool.panel_name()
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn visible(&self, _: &App) -> bool {
        self.shown
    }
}

impl Panel for DockToolPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.tool.title()
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}

impl Render for DockToolPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tool = self.tool;
        let pinned = self.pinned;
        v_flex()
            .id(SharedString::from(format!("dock-panel-{}", tool.key())))
            .role(Role::Region)
            .aria_label(tool.title())
            .test_support()
            .track_focus(&self.focus_handle)
            .key_context(DOCK_CONTEXT)
            .on_action(cx.listener(Self::close))
            .size_full()
            .min_h_0()
            // Design H01: the tool's title with Pin and Close, then the
            // tabs of every tool.
            .child({
                let palette = ramflux_desktop_navigation::palette(cx);
                v_flex()
                    .px(gpui_kit::rems(20.0 / 15.0))
                    .pt(gpui_kit::rems(20.0 / 15.0))
                    .pb(space(3.))
                    .gap(space(3.))
                    .child(
                        h_flex()
                            .gap(space(2.))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(gpui_kit::rems(palette.size_subheading / 15.0))
                                    .font_semibold()
                                    .child(tool.title()),
                            )
                            .child(
                                Button::new(SharedString::from(format!("dock-pin-{}", tool.key())))
                                    .design_secondary(cx)
                                    .selected(pinned)
                                    .design_label(tr(if pinned {
                                        "dock.unpin"
                                    } else {
                                        "dock.pin"
                                    }))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(DockToolEvent::PinToggled(tool));
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "dock-close-{}",
                                    tool.key()
                                )))
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .accessibility_label(tr("common.close"))
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.close(&CloseDock, window, cx),
                                )),
                            ),
                    )
                    .child(DockRail::tabs(tool, self.rail.clone()))
            })
            .child(
                div()
                    .id(SharedString::from(format!("dock-content-{}", tool.key())))
                    .flex_1()
                    .min_h_0()
                    .child(self.content.clone())
                    .test_support(),
            )
    }
}

/// The window width (px) from which the header rail shows its labels.
const RAIL_LABEL_MIN_WIDTH: f32 = 960.0;

/// Opens or closes a tool.
type ToggleTool = dyn Fn(DockTool, &mut Window, &mut App);

/// The tool switcher. Closed, it sits in the conversation header as icon
/// buttons; open, it is the row of tabs under the panel's title (design
/// H01–H05). Each button opens its tool, or closes it when it is the open one.
#[derive(IntoElement)]
pub struct DockRail {
    open: Option<DockTool>,
    labeled: bool,
    tools: Vec<DockTool>,
    on_toggle: Rc<ToggleTool>,
}

impl DockRail {
    /// Icon buttons showing `open` as selected; `on_toggle` opens or closes a tool.
    pub fn new(
        open: Option<DockTool>,
        on_toggle: impl Fn(DockTool, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { open, labeled: false, tools: DockTool::ALL.to_vec(), on_toggle: Rc::new(on_toggle) }
    }

    /// Limits the rail to `tools` (what the open conversation offers).
    pub fn tools(mut self, tools: Vec<DockTool>) -> Self {
        self.tools = tools;
        self
    }

    /// The switcher of an open panel: labelled tabs that dispatch the tools'
    /// toggle actions.
    pub fn tabs(open: DockTool, tools: Vec<DockTool>) -> Self {
        Self {
            open: Some(open),
            labeled: true,
            tools,
            on_toggle: Rc::new(|tool: DockTool, window: &mut Window, cx: &mut App| {
                window.dispatch_action(tool.toggle_action(), cx)
            }),
        }
    }
}

impl RenderOnce for DockRail {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let labeled = self.labeled;
        // Icon and label side by side; under 960 px the label collapses to
        // the icon (the tooltip and the accessible name stay).
        let wide = f32::from(window.viewport_size().width) >= RAIL_LABEL_MIN_WIDTH;
        let buttons = self.tools.iter().copied().map(|tool| {
            let on_toggle = self.on_toggle.clone();
            let open = self.open == Some(tool);
            // The header icons keep `rail-*`; an open panel's labelled tabs
            // are `dock-tab-*`, so both can show at once (board H01).
            let id = if labeled { "dock-tab" } else { "rail" };
            let button = Button::new(SharedString::from(format!("{id}-{}", tool.key())))
                .accessibility_label(tool.title())
                .tooltip_with_action(tool.title(), tool.toggle_action().as_ref(), None)
                .selected(open)
                .toggled(open)
                .on_click(move |_: &ClickEvent, window, cx| on_toggle(tool, window, cx));
            if labeled {
                let button = button.label(tool.title());
                if open { button.design_primary(cx) } else { button.design_secondary(cx) }
            } else if wide {
                button.small().ghost().icon(tool.icon()).label(tool.title())
            } else {
                button.small().ghost().icon(tool.icon())
            }
        });
        h_flex()
            .id(if labeled { "dock-tabs" } else { "dock-rail" })
            .test_support()
            .role(Role::Toolbar)
            .aria_label(tr("dock.tools"))
            .flex_shrink_0()
            .flex_wrap()
            .gap(space(1.))
            .children(buttons)
    }
}

/// A small muted line for empty dock sections.
pub(crate) fn empty_line(key: &str, cx: &App) -> gpui_kit::AnyElement {
    div()
        .px(space(3.))
        .py(space(2.))
        .text_size(text_secondary())
        .text_color(cx.theme().muted_foreground)
        .child(tr(key))
        .into_any_element()
}

/// A section title inside a dock.
pub(crate) fn section(key: &str, cx: &App) -> gpui_kit::AnyElement {
    div()
        .px(space(3.))
        .pt(space(3.))
        .pb(space(1.))
        .text_size(text_caption())
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(tr(key))
        .into_any_element()
}
