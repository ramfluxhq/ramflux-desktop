// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The conversation workspace (P1).
//!
//! Layout: navigation rail | full searchable list | conversation detail and
//! optional dock tools. Compact windows alternate between list and detail. The terminal status strip lives
//! in the window title bar (see `shell`), the command palette above
//! everything (see `palette`).
//!
//! Every view here emits through the [`IntentRoot`] sink; the workspace owns
//! navigation only: the shown context (or a new-conversation draft, or the
//! new-group form), which
//! tool is open or pinned, and the "take me to what needs me" cursor across
//! contexts and accounts.

mod call;
pub(crate) mod composer;
mod context_search;
mod context_stack;
mod conversation;
pub mod docks;
pub mod identity_change;
pub mod mls_group;
mod navigation;
pub mod new_conversation;
pub mod sections;
mod status_strip;

use ramflux_desktop_navigation::scale::space;
use std::sync::Arc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::dock::{
    BasePanelView, DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, DockToggleEvent,
    panel_handle,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, Render, Subscription, Window, px,
};
use ramflux_desktop_core::{
    ContextId, ContextKind, IntentKind, ParticipantId, Scope, UiEventKind, methods, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};

use crate::app::{AccountAttention, StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::confirm::ConfirmStrip;
use crate::root::{ConfirmHost, IntentRoot, RootEvent};

pub use call::{
    CAMERA_SETTINGS, CallBar, CallStageOverlay, CallUiState, IncomingCall, MICROPHONE_SETTINGS,
    PipCorner, VideoFrameSlot, VideoRotation, call_blocked, call_status, is_call_failure_outcome,
};
pub use composer::attachment::Staged;
pub use composer::{Composer, ComposerMode, DraftTarget};
pub use context_stack::{ContextStack, ContextStackEvent};
pub use conversation::{Conversation, TIMERS, timer_label};
pub use docks::prefs::{DockPrefs, LAYOUT_SCHEMA, PrefsStore};
pub use docks::{DockRail, DockTool, DockToolEvent, DockToolPanel};
pub use navigation::{
    RAIL_BORDER_PX, RAIL_LABEL_INNER_PX, RAIL_LABEL_INSET_PX, RAIL_PAD_STEPS, WorkspaceRoute,
    rail_item, rail_item_with_label,
};
pub use new_conversation::{NewConversation, NewConversationEvent};
pub use status_strip::StatusStrip;

use sections::contact_profile::{ContactProfile, ContactProfileEvent};
use sections::{ContactsDirectory, ContactsDirectoryEvent, StrangersArea, StrangersEvent};

use docks::approvals::ApprovalsDock;
use docks::contacts::{ContactsDock, ContactsDockEvent};
use docks::evidence::EvidenceDock;
use docks::objects::ObjectsDock;
use docks::profile::ProfileDock;

/// Dock engine panel name of the conversation field.
const CONVERSATION_PANEL: &str = "Conversation";

/// Freshness window for per-chat identity state and conversation security reads
/// when switching between already-loaded direct conversations.
const IDENTITY_READ_FRESHNESS: std::time::Duration = std::time::Duration::from_secs(30);

/// Last identity & security read metadata for one `(ContextId, ParticipantId)`.
#[derive(Debug, Clone, Copy)]
struct IdentityFreshness {
    fetched_at: std::time::Instant,
    identity_gen: u64,
    security_epoch: Option<u64>,
    context_epoch: Option<u64>,
}

/// Centered MLS modal flows that legitimately sit over a dimmed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MlsModalLayer {
    Create,
    Join,
}

/// MLS group sub-views hosted inside the single non-stacking right-side
/// Group Inspector drawer (back-navigable stack, zero stacked scrims).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MlsInspectorLayer {
    Info,
    Members,
    Invites,
    Requests,
    Settings,
    Notice,
    AdminAux,
}

/// The views of the MLS groups (MLS GUI batch M2): the list, which stands
/// in for the group directory while the app runs on the mock source, the
/// single right-side Group Inspector stack, and the centered modal dialogs.
struct MlsViews {
    section: Entity<mls_group::section::MlsGroupsSection>,
    create: Entity<mls_group::create::MlsCreate>,
    join: Entity<mls_group::join::MlsJoin>,
    invites: Entity<mls_group::invite::MlsInvites>,
    members: Entity<mls_group::members::MlsMembers>,
    info: Entity<mls_group::info::MlsInfo>,
    confirm: Entity<mls_group::confirm::MlsConfirm>,
    requests: Entity<mls_group::requests::MlsRequests>,
    settings: Entity<mls_group::settings::MlsSettings>,
    notice: Entity<mls_group::info::MlsHostNotice>,
    admin_aux: Entity<mls_group::bans::MlsAdminAuxPanel>,
    /// Groups whose server notice was shown while the app runs (the notice
    /// is not kept on disk).
    noticed: std::collections::BTreeSet<(Option<ramflux_desktop_core::AccountId>, String)>,
    /// In-flight mark-read calls per `(account, group_id) -> target log_seq`.
    /// Rolled back on RPC failure so retries are never permanently latched.
    mark_read_in_flight:
        std::collections::BTreeMap<(Option<ramflux_desktop_core::AccountId>, String), u64>,
    /// Confirmed mark-read position per `(account, group_id)` latched only on
    /// `MlsMarkedRead` / `GroupEventKind::Read` confirmation.
    mark_read_confirmed:
        std::collections::BTreeMap<(Option<ramflux_desktop_core::AccountId>, String), u64>,
    /// Centered modal dialogs (`Create`, `Join`), back to front.
    modal_order: Vec<MlsModalLayer>,
    /// Single right-side Group Inspector navigation stack, bottom to top; only
    /// the top layer renders so scrims and sheets never stack.
    inspector_stack: Vec<MlsInspectorLayer>,
    /// The rendered account and its MLS epoch the open panels belong to. A
    /// lock, a removal or an account switch changes it, and every panel,
    /// dialog and confirmation closes with its state.
    scope: (Option<ramflux_desktop_core::AccountId>, u64),
    /// Shared freshness cache deduplicating rapid MLS panel and info reads.
    fetches: mls_group::SharedMlsFetchCache,
    /// The oldest loaded position the last older page of a seek was asked
    /// before: the same page is not asked for twice.
    seek_asked: Option<u64>,
}

impl MlsViews {
    /// Brings a centered modal layer (`Create` / `Join`) to the front.
    fn raise_modal(&mut self, layer: MlsModalLayer) {
        self.modal_order.retain(|l| *l != layer);
        self.modal_order.push(layer);
    }

    fn modal_view(&self, layer: MlsModalLayer) -> gpui_kit::AnyElement {
        match layer {
            MlsModalLayer::Create => self.create.clone().into_any_element(),
            MlsModalLayer::Join => self.join.clone().into_any_element(),
        }
    }

    fn is_inspector_open(&self, layer: MlsInspectorLayer, cx: &App) -> bool {
        match layer {
            MlsInspectorLayer::Info => self.info.read(cx).is_open(),
            MlsInspectorLayer::Members => self.members.read(cx).is_open(),
            MlsInspectorLayer::Invites => self.invites.read(cx).is_open(),
            MlsInspectorLayer::Requests => self.requests.read(cx).is_open(),
            MlsInspectorLayer::Settings => self.settings.read(cx).is_open(),
            MlsInspectorLayer::Notice => self.notice.read(cx).is_open(),
            MlsInspectorLayer::AdminAux => self.admin_aux.read(cx).is_open(),
        }
    }

    fn prune_closed_inspectors(&mut self, cx: &App) {
        let mut kept = Vec::with_capacity(self.inspector_stack.len());
        for layer in self.inspector_stack.iter().copied() {
            if self.is_inspector_open(layer, cx) {
                kept.push(layer);
            }
        }
        self.inspector_stack = kept;
    }

    /// Pushes (or promotes) an inspector sub-view to the top of the single
    /// right-side Group Inspector stack.
    fn push_inspector(&mut self, layer: MlsInspectorLayer, cx: &App) {
        self.prune_closed_inspectors(cx);
        self.inspector_stack.retain(|l| *l != layer);
        self.inspector_stack.push(layer);
    }

    fn set_inspector_can_go_back(&self, layer: MlsInspectorLayer, can_go_back: bool, cx: &mut App) {
        match layer {
            MlsInspectorLayer::Info => {
                self.info.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::Members => {
                self.members.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::Invites => {
                self.invites.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::Requests => {
                self.requests.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::Settings => {
                self.settings.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::Notice => {
                self.notice.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
            MlsInspectorLayer::AdminAux => {
                self.admin_aux.update(cx, |p, _| p.set_can_go_back(can_go_back));
            }
        }
    }

    fn focus_inspector(&self, layer: MlsInspectorLayer, window: &mut Window, cx: &mut App) {
        match layer {
            MlsInspectorLayer::Info => self.info.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::Members => self.members.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::Invites => self.invites.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::Requests => self.requests.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::Settings => self.settings.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::Notice => self.notice.update(cx, |p, cx| p.focus(window, cx)),
            MlsInspectorLayer::AdminAux => self.admin_aux.update(cx, |p, cx| p.focus(window, cx)),
        }
    }

    fn close_inspector_layer(&self, layer: MlsInspectorLayer, window: &mut Window, cx: &mut App) {
        match layer {
            MlsInspectorLayer::Info => self.info.update(cx, |d, cx| d.close(cx)),
            MlsInspectorLayer::Members => self.members.update(cx, |d, cx| d.close(cx)),
            MlsInspectorLayer::Invites => self.invites.update(cx, |d, cx| d.close(cx)),
            MlsInspectorLayer::Requests => self.requests.update(cx, |d, cx| d.close(cx)),
            MlsInspectorLayer::Settings => self.settings.update(cx, |d, cx| d.close(window, cx)),
            MlsInspectorLayer::Notice => self.notice.update(cx, |d, cx| d.close(cx)),
            MlsInspectorLayer::AdminAux => self.admin_aux.update(cx, |d, cx| d.close(cx)),
        }
    }

    fn inspector_view(&self, layer: MlsInspectorLayer) -> gpui_kit::AnyElement {
        match layer {
            MlsInspectorLayer::Info => self.info.clone().into_any_element(),
            MlsInspectorLayer::Members => self.members.clone().into_any_element(),
            MlsInspectorLayer::Invites => self.invites.clone().into_any_element(),
            MlsInspectorLayer::Requests => self.requests.clone().into_any_element(),
            MlsInspectorLayer::Settings => self.settings.clone().into_any_element(),
            MlsInspectorLayer::Notice => self.notice.clone().into_any_element(),
            MlsInspectorLayer::AdminAux => self.admin_aux.clone().into_any_element(),
        }
    }

    /// Closes every inspector view and clears the inspector stack.
    fn close_inspector_all(&mut self, window: &mut Window, cx: &mut App) {
        self.inspector_stack.clear();
        self.invites.update(cx, |d, cx| d.close(cx));
        self.members.update(cx, |d, cx| d.close(cx));
        self.info.update(cx, |d, cx| d.close(cx));
        self.requests.update(cx, |d, cx| d.close(cx));
        self.settings.update(cx, |d, cx| d.close(window, cx));
        self.notice.update(cx, |d, cx| d.close(cx));
        self.admin_aux.update(cx, |d, cx| d.close(cx));
    }

    /// Closes every panel, dialog and confirmation; each drops its state.
    fn close_all(&mut self, window: &mut Window, cx: &mut App) {
        self.create.update(cx, |d, cx| d.close(cx));
        self.join.update(cx, |d, cx| d.close(window, cx));
        self.close_inspector_all(window, cx);
        self.confirm.update(cx, |d, cx| d.close(cx));
    }
}

/// One dock tool: its frame entity and the handle the dock engine holds.
struct ToolSlot {
    tool: DockTool,
    panel: Entity<DockToolPanel>,
    handle: Arc<dyn BasePanelView>,
}

/// The workspace view.
pub struct Workspace {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    stack: Entity<ContextStack>,
    conversation: Entity<Conversation>,
    composer: Entity<Composer>,
    new_conversation: Entity<NewConversation>,
    identity_sheet: Entity<identity_change::IdentitySheet>,
    mls: MlsViews,
    dock_area: Entity<DockArea>,
    tools: Vec<ToolSlot>,
    objects: Entity<ObjectsDock>,
    contacts: Entity<ContactsDock>,
    evidence: Entity<EvidenceDock>,
    profile: Entity<ProfileDock>,
    call_ui: Entity<CallUiState>,
    call_bar: Entity<CallBar>,
    call_stage: Entity<CallStageOverlay>,
    incoming_call: Entity<IncomingCall>,
    contact_directory: Entity<ContactsDirectory>,
    contact_profile: Entity<ContactProfile>,
    strangers: Entity<StrangersArea>,
    agent_roster: Entity<sections::agents::AgentRoster>,
    /// A group was chosen in the group directory since it was opened.
    group_shown: bool,
    open_tool: Option<DockTool>,
    prefs: DockPrefs,
    prefs_store: PrefsStore,
    current: Option<ContextId>,
    /// Context explicitly reopened while an unhide call (`hidden: false`) is in flight.
    unhiding: Option<ContextId>,
    /// Set while waiting for `conversation.notepad.get` to materialize the Notepad context.
    pending_open_notepad: bool,
    /// Transient confirmation pill shown after `conversation.save_to_notepad` succeeds.
    notepad_saved_toast: bool,
    /// Monotonic generation counter for auto-dismissing `notepad_saved_toast`.
    notepad_toast_gen: u64,
    route: WorkspaceRoute,
    list_visible: bool,
    focus_handle: FocusHandle,
    /// The status banner shown at the top of the content column.
    status: Option<Entity<status_strip::StatusStrip>>,
    /// Active `(account, mls_epoch)` scope of `identity_freshness`.
    identity_freshness_scope: (Option<ramflux_desktop_core::AccountId>, u64),
    /// Whether `Listing::Devices` was already loaded for the active scope so
    /// initial Priority 2 startup `device.list` arrival does not wipe warm
    /// chat freshness while subsequent device changes still invalidate it.
    devices_listed_seen: bool,
    /// Per-`(context_id, participant_id)` freshness tracking for direct chat
    /// `ReadIdentityState` / `ReadConversationSecurity` reads.
    identity_freshness: std::collections::BTreeMap<(ContextId, ParticipantId), IdentityFreshness>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Workspace {
    /// A workspace over `store`, emitting through `root`, with dock layout
    /// preferences from `prefs_store`.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        prefs_store: PrefsStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sink = IntentRoot::sink(&root);
        let composer = cx.new(|cx| Composer::new(store.clone(), window, cx));
        let new_conversation = cx.new(|cx| NewConversation::new(store.clone(), cx));
        let identity_sheet = cx
            .new(|cx| identity_change::IdentitySheet::new(store.clone(), sink.clone(), window, cx));
        let (mls_scope, devices_listed_seen) = {
            let handle = store.read(cx);
            (
                (handle.active_account().cloned(), handle.store().mls_epoch()),
                handle.store().is_listed(ramflux_desktop_core::Listing::Devices),
            )
        };
        let mls_fetches = mls_group::MlsFetchCache::shared(mls_scope.clone());
        let mls = MlsViews {
            section: cx.new(|cx| {
                mls_group::section::MlsGroupsSection::new(store.clone(), sink.clone(), window, cx)
            }),
            create: cx.new(|cx| {
                mls_group::create::MlsCreate::new(store.clone(), sink.clone(), window, cx)
            }),
            join: cx
                .new(|cx| mls_group::join::MlsJoin::new(store.clone(), sink.clone(), window, cx)),
            invites: cx.new(|cx| {
                mls_group::invite::MlsInvites::new(
                    store.clone(),
                    sink.clone(),
                    mls_fetches.clone(),
                    window,
                    cx,
                )
            }),
            members: cx.new(|cx| {
                mls_group::members::MlsMembers::new(
                    store.clone(),
                    sink.clone(),
                    mls_fetches.clone(),
                    window,
                    cx,
                )
            }),
            info: cx.new(|cx| {
                mls_group::info::MlsInfo::new(
                    store.clone(),
                    sink.clone(),
                    mls_fetches.clone(),
                    window,
                    cx,
                )
            }),
            confirm: cx.new(|cx| {
                mls_group::confirm::MlsConfirm::new(store.clone(), sink.clone(), window, cx)
            }),
            requests: cx.new(|cx| {
                mls_group::requests::MlsRequests::new(
                    store.clone(),
                    sink.clone(),
                    mls_fetches.clone(),
                    window,
                    cx,
                )
            }),
            settings: cx.new(|cx| {
                mls_group::settings::MlsSettings::new(store.clone(), sink.clone(), window, cx)
            }),
            notice: cx.new(|cx| mls_group::info::MlsHostNotice::new(store.clone(), cx)),
            admin_aux: cx.new(|cx| {
                mls_group::bans::MlsAdminAuxPanel::new(
                    store.clone(),
                    sink.clone(),
                    mls_fetches.clone(),
                    window,
                    cx,
                )
            }),
            noticed: std::collections::BTreeSet::new(),
            mark_read_in_flight: std::collections::BTreeMap::new(),
            mark_read_confirmed: std::collections::BTreeMap::new(),
            modal_order: vec![MlsModalLayer::Create, MlsModalLayer::Join],
            inspector_stack: Vec::new(),
            scope: mls_scope.clone(),
            fetches: mls_fetches,
            seek_asked: None,
        };
        let stack = cx.new(|cx| ContextStack::new(store.clone(), window, cx));
        let conversation =
            cx.new(|cx| Conversation::new(store.clone(), root.clone(), composer.clone(), cx));
        let objects = cx.new(|cx| {
            ObjectsDock::new(store.clone(), dock_sink(&sink, DockTool::Objects), window, cx)
        });
        let contacts = cx.new(|cx| {
            ContactsDock::new(store.clone(), dock_sink(&sink, DockTool::Contacts), window, cx)
        });
        let approvals = cx.new(|cx| ApprovalsDock::new(store.clone(), sink.clone(), cx));
        let evidence = cx.new(|cx| EvidenceDock::new(store.clone(), cx));
        let profile = cx.new(|cx| {
            ProfileDock::new(store.clone(), contacts.clone(), evidence.clone(), sink.clone(), cx)
        });
        let call_ui = cx.new(|cx| CallUiState::new(store.clone(), sink.clone(), window, cx));
        {
            let composer = composer.clone();
            call_ui.update(cx, |ui, _| {
                ui.set_return_focus(move |window, cx| {
                    composer.update(cx, |composer, cx| composer.focus(window, cx));
                });
            });
        }
        let call_bar = cx.new(|cx| CallBar::new(call_ui.clone(), cx));
        let call_stage = cx.new(|cx| CallStageOverlay::new(call_ui.clone(), cx));
        let incoming_call = cx.new(|cx| IncomingCall::new(store.clone(), sink.clone(), cx));
        let contact_directory =
            cx.new(|cx| ContactsDirectory::new(store.clone(), sink.clone(), window, cx));
        let contact_profile = cx.new(|cx| ContactProfile::new(store.clone(), sink.clone(), cx));
        let strangers = cx.new(|cx| StrangersArea::new(store.clone(), sink.clone(), window, cx));
        let agent_roster =
            cx.new(|cx| sections::agents::AgentRoster::new(store.clone(), window, cx));
        let contents: [(DockTool, gpui_kit::AnyView); 4] = [
            (DockTool::Objects, objects.clone().into()),
            (DockTool::Contacts, profile.clone().into()),
            (DockTool::Approvals, approvals.into()),
            (DockTool::Evidence, evidence.clone().into()),
        ];
        let tools: Vec<ToolSlot> = contents
            .into_iter()
            .map(|(tool, content)| {
                let panel = cx.new(|cx| DockToolPanel::new(tool, content, cx));
                ToolSlot { tool, handle: panel_handle(panel.clone()), panel }
            })
            .collect();
        let prefs = prefs_store.load();
        let conversation_handle = panel_handle(conversation.clone());
        let (dock_area, _skin) =
            DockSkin::dock_area("workspace-dock", docks::layout::engine_version(), window, cx);
        dock_area.update(cx, |area, cx| {
            let center = DockLayout::tabs().panel_view(conversation_handle.clone(), cx);
            area.set_center(center, window, cx);
            let right = tools.iter().fold(DockLayout::tabs(), |layout, slot| {
                layout.panel_view(slot.handle.clone(), cx)
            });
            area.set_dock(DockPlacement::Right, right, window, cx);
            area.set_dock_collapsible(DockPlacement::Right, true, window, cx);
            area.set_dock_size(DockPlacement::Right, px(prefs.width), window, cx);
        });
        let mut named: Vec<(&'static str, Arc<dyn BasePanelView>)> =
            vec![(CONVERSATION_PANEL, conversation_handle)];
        named.extend(tools.iter().map(|slot| (slot.tool.panel_name(), slot.handle.clone())));
        let names: Vec<&str> = named.iter().map(|(name, _)| *name).collect();
        if let Some(layout) =
            prefs.layout.clone().filter(|layout| docks::layout::restorable(layout, &names))
        {
            docks::layout::register_existing(&named, cx);
            dock_area.update(cx, |area, cx| {
                if area.load(layout, window, cx).is_ok() {
                    area.set_dock_collapsible(DockPlacement::Right, true, window, cx);
                }
            });
        }
        // Summoned tools start closed; a pinned tool reopens below.
        dock_area.update(cx, |area, cx| {
            if area.is_dock_open(DockPlacement::Right) {
                area.toggle_dock(DockPlacement::Right, window, cx);
            }
        });

        let reaction_overlay = crate::moments::reaction_bar::overlay_entity(cx);
        let mut subscriptions = vec![
            cx.observe_window_bounds(window, |this, window, cx| {
                let compact = f32::from(window.viewport_size().width)
                    / f32::from(window.rem_size())
                    < 800.0 / 15.0;
                if compact && this.list_visible {
                    this.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.mls_mark_read(window, cx);
                }
            }),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                if let StoreEvent::Changed(changes) = event {
                    // A lock, a removal or an account switch: nothing of the
                    // MLS panels survives, so nothing reopens stale.
                    let scope = {
                        let handle = this.store.read(cx);
                        (handle.active_account().cloned(), handle.store().mls_epoch())
                    };
                    if scope != this.mls.scope {
                        this.mls.scope = scope.clone();
                        this.mls.fetches.borrow_mut().sync_scope(scope.clone());
                        this.mls.mark_read_in_flight.clear();
                        this.mls.mark_read_confirmed.clear();
                        this.mls.close_all(window, cx);
                        this.conversation.update(cx, |field, cx| field.cancel_seek(cx));
                    }
                    let devices_listed_now = this
                        .store
                        .read(cx)
                        .store()
                        .is_listed(ramflux_desktop_core::Listing::Devices);
                    let had_devices_listed = this.devices_listed_seen;
                    if scope != this.identity_freshness_scope {
                        this.identity_freshness_scope = scope;
                        this.devices_listed_seen = devices_listed_now;
                        this.identity_freshness.clear();
                    } else if changes.is_reset()
                        || (had_devices_listed && !changes.domain().devices.is_empty())
                        || (changes.domain().source_status
                            && this.store.read(cx).store().source_status()
                                != ramflux_desktop_core::SourceStatus::Connected)
                    {
                        this.devices_listed_seen = devices_listed_now;
                        this.identity_freshness.clear();
                    } else {
                        this.devices_listed_seen = devices_listed_now;
                        if !this.identity_freshness.is_empty() {
                            let store = this.store.read(cx).store();
                            this.identity_freshness.retain(|(ctx, peer), entry| {
                                if store.identity_change_gen(peer) != entry.identity_gen {
                                    return false;
                                }
                                let current_ctx_epoch = store.context(ctx).and_then(|c| c.epoch);
                                if current_ctx_epoch != entry.context_epoch {
                                    return false;
                                }
                                let current_sec_epoch = store.security(ctx).map(|s| s.epoch);
                                match (entry.security_epoch, current_sec_epoch) {
                                    (None, Some(ep)) => {
                                        entry.security_epoch = Some(ep);
                                        true
                                    }
                                    (Some(prev), next) => next == Some(prev),
                                    (None, None) => true,
                                }
                            });
                        }
                    }
                    if let Some(unhiding) = this.unhiding.clone()
                        && this.store.read(cx).store().context(&unhiding).is_some_and(|c| !c.hidden)
                    {
                        this.unhiding = None;
                    }
                    if this.pending_open_notepad {
                        let found = this
                            .store
                            .read(cx)
                            .store()
                            .contexts()
                            .find(|c| c.is_notepad())
                            .map(|c| c.id.clone());
                        if let Some(notepad_id) = found {
                            this.pending_open_notepad = false;
                            this.select_context(Some(notepad_id), window, cx);
                            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                        }
                    }
                    if changes
                        .domain()
                        .succeeded_methods
                        .contains(ramflux_desktop_core::methods::CONVERSATION_SAVE_TO_NOTEPAD)
                    {
                        this.show_notepad_saved_toast(cx);
                    }
                    if let Some(cur) = this.current.clone()
                        && changes.domain().contexts.contains(&cur)
                        && this.unhiding.as_ref() != Some(&cur)
                        && this.store.read(cx).store().context(&cur).is_some_and(|c| c.hidden)
                    {
                        if this.route == WorkspaceRoute::Groups {
                            this.group_shown = false;
                            this.mls.section.update(cx, |s, cx| s.set_selected(None, cx));
                        }
                        this.select_context(None, window, cx);
                    }
                    if changes.touches_context_stack() {
                        this.ensure_current(window, cx);
                    }
                    if changes.touches_status() {
                        this.sync_composer(cx);
                        cx.notify();
                    }
                    if !changes.domain().accounts.is_empty() {
                        // What was kept for a removed account goes with it.
                        let known: std::collections::BTreeSet<_> =
                            this.store.read(cx).accounts().cloned().collect();
                        let kept = |who: &Option<ramflux_desktop_core::AccountId>| {
                            who.as_ref().is_none_or(|id| known.contains(id))
                        };
                        this.mls.noticed.retain(|(who, _)| kept(who));
                        this.mls.mark_read_in_flight.retain(|(who, _), _| kept(who));
                        this.mls.mark_read_confirmed.retain(|(who, _), _| kept(who));
                    }
                    let account = this.store.read(cx).active_account().cloned();
                    for (group, &read_seq) in &changes.domain().mls_marked_read {
                        let key = (account.clone(), group.clone());
                        let sent = this.mls.mark_read_in_flight.remove(&key);
                        let all_read = this
                            .store
                            .read(cx)
                            .store()
                            .mls_group(group)
                            .is_some_and(|s| s.unread == 0);
                        let entry = this.mls.mark_read_confirmed.entry(key).or_insert(0);
                        *entry = (*entry).max(read_seq);
                        if all_read && let Some(sent) = sent {
                            *entry = (*entry).max(sent);
                        }
                    }
                    for group in &changes.domain().mls_mark_read_failed {
                        let key = (account.clone(), group.clone());
                        this.mls.mark_read_in_flight.remove(&key);
                    }
                    if !changes.domain().mls.is_empty() {
                        let current_failed = this
                            .current
                            .as_ref()
                            .and_then(ramflux_desktop_core::mls_group::group_of)
                            .is_some_and(|g| changes.domain().mls_mark_read_failed.contains(g));
                        if !current_failed {
                            this.mls_mark_read(window, cx);
                        }
                        this.seek_step(window, cx);
                    }
                }
            }),
            cx.subscribe_in(&stack, window, |this, _, event: &ContextStackEvent, window, cx| {
                match event {
                    ContextStackEvent::Selected(id) => {
                        this.select_context(Some(id.clone()), window, cx);
                        this.list_visible = false;
                        this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                        cx.notify();
                    }
                    ContextStackEvent::OpenNotepad => {
                        this.open_notepad(window, cx);
                    }
                    ContextStackEvent::NewConversation(participant) => {
                        this.open_conversation_with(participant.clone(), window, cx);
                    }
                    ContextStackEvent::AddContact => this.open_add_contact(window, cx),
                    ContextStackEvent::NewGroup => this.open_new_group(window, cx),
                    ContextStackEvent::Strangers => {
                        this.navigate(WorkspaceRoute::Strangers, window, cx)
                    }
                    ContextStackEvent::Pin { context_id, pinned } => {
                        IntentRoot::sink(&this.root)
                            .scoped(Scope::Context(context_id.clone()))
                            .emit(UiEventKind::PinToggled { pinned: *pinned }, window, cx);
                    }
                    ContextStackEvent::Archive { context_id, archived } => {
                        IntentRoot::sink(&this.root)
                            .scoped(Scope::Panel("context_stack".to_owned()))
                            .emit(
                                UiEventKind::ContextArchiveRequested {
                                    context_id: context_id.clone(),
                                    archived: *archived,
                                },
                                window,
                                cx,
                            );
                    }
                    ContextStackEvent::Hide { context_id } => {
                        if this.unhiding.as_ref() == Some(context_id) {
                            this.unhiding = None;
                        }
                        IntentRoot::sink(&this.root)
                            .scoped(Scope::Panel("context_stack".to_owned()))
                            .emit(
                                UiEventKind::ContextHideRequested {
                                    context_id: context_id.clone(),
                                    hidden: true,
                                },
                                window,
                                cx,
                            );
                    }
                    ContextStackEvent::Purge { context_id } => {
                        if this.unhiding.as_ref() == Some(context_id) {
                            this.unhiding = None;
                        }
                        IntentRoot::sink(&this.root)
                            .scoped(Scope::Panel("context_stack".to_owned()))
                            .emit(
                                UiEventKind::ContextPurgeRequested {
                                    context_id: context_id.clone(),
                                },
                                window,
                                cx,
                            );
                    }
                }
            }),
            cx.subscribe_in(
                &agent_roster,
                window,
                |this, _, event: &sections::agents::AgentRosterEvent, window, cx| match event {
                    sections::agents::AgentRosterEvent::Selected(agent) => {
                        this.agent_roster
                            .update(cx, |roster, cx| roster.set_selected(Some(agent.clone()), cx));
                        this.open_conversation_with(agent.clone(), window, cx);
                        this.list_visible = false;
                        cx.notify();
                    }
                    sections::agents::AgentRosterEvent::Manage => {
                        window.dispatch_action(Box::new(crate::actions::OpenAgentsSettings), cx);
                    }
                    sections::agents::AgentRosterEvent::NewGroup => this.open_new_group(window, cx),
                },
            ),
            cx.subscribe_in(
                &contact_directory,
                window,
                |this, _, event: &ContactsDirectoryEvent, window, cx| match event {
                    ContactsDirectoryEvent::Selected(id) => {
                        this.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
                        this.contact_directory
                            .update(cx, |list, cx| list.set_selected(Some(id.clone()), cx));
                        this.contact_profile.update(cx, |profile, cx| {
                            profile.set_participant(Some(id.clone()), cx)
                        });
                        this.list_visible = false;
                        cx.notify();
                    }
                    ContactsDirectoryEvent::AddContact => this.open_add_contact(window, cx),
                    ContactsDirectoryEvent::Strangers => {
                        this.navigate(WorkspaceRoute::Strangers, window, cx)
                    }
                    ContactsDirectoryEvent::People => {
                        this.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
                        this.contact_directory.update(cx, |list, cx| list.set_selected(None, cx));
                        this.contact_profile
                            .update(cx, |profile, cx| profile.set_participant(None, cx));
                        // Compact widths show the table in place of the list.
                        this.list_visible = false;
                        cx.notify();
                    }
                    ContactsDirectoryEvent::Groups => {
                        this.navigate(WorkspaceRoute::Groups, window, cx)
                    }
                    ContactsDirectoryEvent::Message(participant) => {
                        // From the Contacts section the chat takes the window.
                        this.route = WorkspaceRoute::Messages;
                        this.stack.update(cx, |stack, cx| {
                            stack.set_filter(context_stack::ListFilter::Messages, cx)
                        });
                        this.open_conversation_with(participant.clone(), window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &contact_profile,
                window,
                |this, _, event: &ContactProfileEvent, window, cx| {
                    let ContactProfileEvent::Message(participant) = event;
                    this.route = WorkspaceRoute::Messages;
                    this.stack.update(cx, |stack, cx| {
                        stack.set_filter(context_stack::ListFilter::Messages, cx)
                    });
                    this.open_conversation_with(participant.clone(), window, cx);
                },
            ),
            cx.subscribe_in(&strangers, window, |this, _, event: &StrangersEvent, window, cx| {
                match event {
                    StrangersEvent::Selected(_) => {
                        this.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
                        this.list_visible = false;
                        cx.notify();
                    }
                    StrangersEvent::Back => this.navigate(WorkspaceRoute::Contacts, window, cx),
                }
            }),
            cx.subscribe_in(
                &mls.section,
                window,
                |this, _, event: &mls_group::section::MlsSectionEvent, window, cx| {
                    let mls_group::section::MlsSectionEvent::Selected(id) = event;
                    this.show_mls_group(id.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.create,
                window,
                |this, _, event: &mls_group::create::MlsCreateEvent, window, cx| {
                    let mls_group::create::MlsCreateEvent::Created(group_id) = event;
                    this.mls_created(group_id.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.join,
                window,
                |this, _, event: &mls_group::join::MlsJoinEvent, window, cx| {
                    let mls_group::join::MlsJoinEvent::Open(group_id) = event;
                    let id = ramflux_desktop_core::mls_group::context_id(group_id);
                    if this.store.read(cx).store().context(&id).is_some() {
                        this.show_mls_group(id, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &mls.info,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.members,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.invites,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.requests,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.settings,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.notice,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.admin_aux,
                window,
                |this, _, event: &mls_group::InspectorNav, window, cx| {
                    this.handle_mls_inspector_nav(*event, window, cx);
                },
            ),
            cx.subscribe_in(
                &mls.confirm,
                window,
                |this, _, _: &mls_group::ConfirmClosed, window, cx| {
                    this.mls.prune_closed_inspectors(cx);
                    if let Some(&top) = this.mls.inspector_stack.last() {
                        this.mls.focus_inspector(top, window, cx);
                    }
                    cx.notify();
                },
            ),
            cx.observe(&mls.create, |_, _, cx| cx.notify()),
            cx.observe(&mls.join, |_, _, cx| cx.notify()),
            cx.observe(&mls.invites, |_, _, cx| cx.notify()),
            cx.observe(&mls.members, |_, _, cx| cx.notify()),
            cx.observe(&mls.info, |_, _, cx| cx.notify()),
            cx.observe(&mls.confirm, |_, _, cx| cx.notify()),
            cx.observe(&mls.requests, |_, _, cx| cx.notify()),
            cx.observe(&mls.settings, |_, _, cx| cx.notify()),
            cx.observe(&mls.notice, |_, _, cx| cx.notify()),
            cx.observe(&mls.admin_aux, |_, _, cx| cx.notify()),
            cx.observe(&strangers, |_, _, cx| cx.notify()),
            cx.observe(&contacts, |_, _, cx| cx.notify()),
            cx.subscribe_in(&contacts, window, |this, _, event: &ContactsDockEvent, window, cx| {
                let ContactsDockEvent::MessageRequested(participant) = event;
                // From the Contacts section the chat takes the window.
                this.route = WorkspaceRoute::Messages;
                this.stack.update(cx, |stack, cx| {
                    stack.set_filter(context_stack::ListFilter::Messages, cx)
                });
                this.open_conversation_with(participant.clone(), window, cx);
            }),
            cx.subscribe_in(
                &new_conversation,
                window,
                |this, _, event: &NewConversationEvent, window, cx| {
                    let NewConversationEvent::Started(id) = event;
                    this.select_context(Some(id.clone()), window, cx);
                    this.composer.update(cx, |composer, cx| {
                        composer.clear(window, cx);
                        composer.focus(window, cx);
                    });
                },
            ),
            cx.observe(&new_conversation, |this, _, cx| this.sync_composer(cx)),
            // The sheet opens and closes by itself: the workspace draws it.
            cx.observe(&identity_sheet, |_, _, cx| cx.notify()),
            cx.observe(&call_ui, |_, _, cx| cx.notify()),
            cx.observe(&reaction_overlay, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &root,
                window,
                |this, root, event: &RootEvent, window, cx| match event {
                    RootEvent::ConfirmClosed => {
                        if root.read(cx).host() == ConfirmHost::Workspace {
                            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                        }
                    }
                    RootEvent::SurfaceChanged(_) => {}
                    RootEvent::ConfirmDeclined(_) => {}
                    RootEvent::ReviewIdentity(participant) => {
                        let participant = participant.clone();
                        let direct_ctx = {
                            let store = this.store.read(cx).store();
                            selectors::contexts_with(store, &participant)
                                .into_iter()
                                .find(|c| c.kind == ContextKind::Direct)
                                .map(|c| c.id.clone())
                        };
                        if let Some(ctx) = direct_ctx {
                            this.read_identity(&ctx, true, cx);
                        } else {
                            this.store.update(cx, |store, cx| {
                                store.dispatch(
                                    ramflux_desktop_core::Intent::human(
                                        ramflux_desktop_core::IntentKind::ReadIdentityState {
                                            participant_id: participant.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            });
                        }
                        this.identity_sheet.update(cx, |sheet, cx| {
                            sheet.open(participant, window, cx);
                        });
                    }
                    RootEvent::MlsPanel(panel) => this.open_mls_panel(panel.clone(), window, cx),
                },
            ),
            cx.subscribe(&dock_area, |this, _, event: &DockToggleEvent, cx| {
                if !event.is_open() {
                    this.open_tool = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&dock_area, |this, area, event: &DockEvent, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    let area = area.read(cx);
                    if let Some(width) = area.dock_size(DockPlacement::Right) {
                        this.prefs.width = f32::from(width);
                    }
                    let layout = Some(area.dump(cx));
                    if layout != this.prefs.layout {
                        this.prefs.layout = layout;
                        this.prefs_store.save(&this.prefs);
                    }
                }
            }),
            // The composer keeps the backend's reasons translated.
            crate::i18n::observe_locale(window, cx, |this, _, cx| this.sync_composer(cx)),
        ];
        for slot in &tools {
            subscriptions.push(cx.subscribe_in(
                &slot.panel,
                window,
                |this, _, event: &DockToolEvent, window, cx| match *event {
                    DockToolEvent::PinToggled(tool) => this.toggle_pinned(tool, cx),
                    DockToolEvent::CloseRequested(_) => {
                        this.close_dock(window, cx);
                        this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                    }
                },
            ));
        }

        let mut workspace = Self {
            store,
            root,
            stack,
            conversation,
            composer,
            new_conversation,
            identity_sheet,
            mls,
            dock_area,
            tools,
            objects,
            contacts,
            evidence,
            profile,
            call_ui,
            call_bar,
            call_stage,
            incoming_call,
            contact_directory,
            contact_profile,
            strangers,
            agent_roster,
            group_shown: false,
            open_tool: None,
            prefs,
            prefs_store,
            current: None,
            unhiding: None,
            pending_open_notepad: false,
            notepad_saved_toast: false,
            notepad_toast_gen: 0,
            route: WorkspaceRoute::Messages,
            list_visible: true,
            focus_handle: cx.focus_handle(),
            status: None,
            identity_freshness_scope: mls_scope,
            devices_listed_seen,
            identity_freshness: std::collections::BTreeMap::new(),
            _subscriptions: subscriptions,
        };
        workspace.ensure_current(window, cx);
        workspace.list_visible = true;
        if let Some(tool) = workspace.prefs.pinned {
            workspace.sync_pins(cx);
            workspace.open_tool(tool, window, cx);
        }
        workspace
    }

    /// The shown context.
    pub fn current_context(&self) -> Option<&ContextId> {
        self.current.as_ref()
    }

    /// Shared 1:1 call presentation state (expanded stage vs minimized strip).
    pub fn call_ui(&self) -> &Entity<CallUiState> {
        &self.call_ui
    }

    pub(super) fn minimize_call_stage(&mut self, cx: &mut App) {
        self.call_ui.update(cx, |ui, cx| ui.minimize_for_navigation(cx));
    }

    /// The conversation field.
    pub fn conversation(&self) -> &Entity<Conversation> {
        &self.conversation
    }

    /// The composer.
    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    /// The objects dock content.
    pub fn objects_dock(&self) -> &Entity<ObjectsDock> {
        &self.objects
    }

    /// The contacts dock content.
    pub fn contacts_dock(&self) -> &Entity<ContactsDock> {
        &self.contacts
    }

    /// The new-conversation draft.
    pub fn new_conversation(&self) -> &Entity<NewConversation> {
        &self.new_conversation
    }

    /// The contact directory (contacts route list pane).
    pub fn contact_directory(&self) -> &Entity<ContactsDirectory> {
        &self.contact_directory
    }

    /// The contact profile (contacts route detail pane).
    pub fn contact_profile(&self) -> &Entity<ContactProfile> {
        &self.contact_profile
    }

    /// Gives the workspace the window's status banner to show at the top of
    /// its content column.
    pub fn set_status(&mut self, status: Entity<StatusStrip>) {
        self.status = Some(status);
    }

    /// The agent roster (agents route).
    pub fn agent_roster(&self) -> &Entity<sections::agents::AgentRoster> {
        &self.agent_roster
    }

    /// The strangers area (strangers route).
    pub fn strangers(&self) -> &Entity<StrangersArea> {
        &self.strangers
    }

    /// The identity change sheet.
    pub fn identity_sheet(&self) -> &Entity<identity_change::IdentitySheet> {
        &self.identity_sheet
    }

    /// The MLS groups list.
    pub fn mls_section(&self) -> &Entity<mls_group::section::MlsGroupsSection> {
        &self.mls.section
    }

    /// Shows an MLS group: its conversation in the shared view.
    pub fn show_mls_group(&mut self, id: ContextId, window: &mut Window, cx: &mut Context<Self>) {
        if self.current.as_ref() != Some(&id) {
            self.mls.close_inspector_all(window, cx);
        }
        self.group_shown = true;
        self.select_context(Some(id.clone()), window, cx);
        self.mls.section.update(cx, |section, cx| section.set_selected(Some(id), cx));
        cx.notify();
    }

    fn handle_mls_inspector_nav(
        &mut self,
        nav: mls_group::InspectorNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match nav {
            mls_group::InspectorNav::Back => {
                self.mls.prune_closed_inspectors(cx);
                if let Some(top) = self.mls.inspector_stack.pop() {
                    self.mls.close_inspector_layer(top, window, cx);
                }
                self.mls.prune_closed_inspectors(cx);
                if let Some(&prev) = self.mls.inspector_stack.last() {
                    self.mls.focus_inspector(prev, window, cx);
                }
                cx.notify();
            }
            mls_group::InspectorNav::Close => {
                self.mls.close_inspector_all(window, cx);
                cx.notify();
            }
        }
    }

    /// A group was created: it opens, then the invite panel, then the
    /// one-time notice about the group's server (once per account and group
    /// while the app runs; it is not kept on disk).
    /// While a confirmation is in front, the group opens behind it and no
    /// panel opens or takes the keyboard focus from it.
    fn mls_created(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_mls_group(ramflux_desktop_core::mls_group::context_id(&group_id), window, cx);
        if self.mls.confirm.read(cx).is_open() {
            return;
        }
        self.mls.invites.update(cx, |panel, cx| panel.open(group_id.clone(), window, cx));
        self.mls.push_inspector(MlsInspectorLayer::Invites, cx);
        let account = self.store.read(cx).active_account().cloned();
        // What was kept for a removed account goes with it.
        {
            let handle = self.store.read(cx);
            let known: std::collections::BTreeSet<_> = handle.accounts().cloned().collect();
            self.mls.noticed.retain(|(who, _)| who.as_ref().is_none_or(|id| known.contains(id)));
        }
        if self.mls.noticed.insert((account, group_id.clone())) {
            self.mls.notice.update(cx, |notice, cx| notice.open(group_id, window, cx));
            self.mls.push_inspector(MlsInspectorLayer::Notice, cx);
        }
    }

    /// An MLS group was opened: its newest page and its info are read once,
    /// and the host is asked for news (the policy coalesces that to once
    /// every five seconds per group).
    fn mls_opened(&mut self, id: &ContextId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = ramflux_desktop_core::mls_group::group_of(id).map(str::to_owned) else {
            return;
        };
        let sink = IntentRoot::sink(&self.root).scoped(Scope::Context(id.clone()));
        // Opening again lets a mark-read that failed or was dropped be sent once more.
        let account = self.store.read(cx).active_account().cloned();
        self.mls.mark_read_in_flight.remove(&(account, group.clone()));
        let (kept, read_only, mutation_gen, info_failed) = {
            let store = self.store.read(cx).store();
            (
                store.mls_timeline(&group).is_some_and(|tl| tl.loaded),
                store.mls_read_only(&group).is_some(),
                store.mls_mutation_gen(&group),
                store.mls_failure(methods::MLS_GROUP_INFO, Some(&group)).is_some(),
            )
        };
        if !kept {
            sink.emit(
                UiEventKind::MlsHistoryRequested {
                    group_id: group.clone(),
                    direction: ramflux_desktop_core::mls_group::HistoryDirection::Newest,
                },
                window,
                cx,
            );
        }
        if !read_only {
            let now = cx.background_executor().now();
            let fetch_info = {
                let mut cache = self.mls.fetches.borrow_mut();
                cache.sync_scope(self.mls.scope.clone());
                if info_failed {
                    cache.mark_fetched(mls_group::MlsFetchKind::Info, &group, now, mutation_gen);
                    true
                } else {
                    cache.should_fetch_and_mark(
                        mls_group::MlsFetchKind::Info,
                        &group,
                        now,
                        mutation_gen,
                    )
                }
            };
            if fetch_info {
                sink.emit(UiEventKind::MlsInfoRequested { group_id: group.clone() }, window, cx);
            }
            sink.emit(UiEventKind::MlsRefreshPressed { group_id: group }, window, cx);
        }
        if kept {
            self.mls_mark_read(window, cx);
        }
    }

    /// The shown MLS group is read up to its newest known post (the position
    /// only moves forward; the policy refuses a call that would not move it).
    /// Tracks in-flight vs confirmed separately so a failed RPC rolls back and
    /// retries on the next open or window activation.
    fn mls_mark_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.current.clone() else { return };
        let Some(group) = ramflux_desktop_core::mls_group::group_of(&id).map(str::to_owned) else {
            return;
        };
        if !window.is_window_active() {
            return;
        }
        let account = self.store.read(cx).active_account().cloned();
        let store = self.store.read(cx).store();
        let Some(tl) = store.mls_timeline(&group).filter(|tl| tl.loaded) else { return };
        let Some(summary) = store.mls_group(&group) else { return };
        if store.mls_read_only(&group).is_some() {
            return;
        }
        let read = summary.read_log_seq;
        let target = tl.last_log_seq.max(summary.last_log_seq);
        if (summary.unread > 0 || tl.last_log_seq > read) && target > read {
            // One in-flight call per position until confirmed or rolled back.
            let key = (account, group.clone());
            if self.mls.mark_read_in_flight.get(&key).is_some_and(|&sent| sent >= target) {
                return;
            }
            if summary.unread == 0
                && self
                    .mls
                    .mark_read_confirmed
                    .get(&key)
                    .is_some_and(|&confirmed| confirmed >= target)
            {
                return;
            }
            self.mls.mark_read_in_flight.insert(key, target);
            IntentRoot::sink(&self.root).scoped(Scope::Context(id)).emit(
                UiEventKind::MlsMarkReadRequested { group_id: group, log_seq: target },
                window,
                cx,
            );
        }
    }

    /// Opens a panel or dialog of the MLS groups. Nothing is sent by opening.
    fn open_mls_panel(
        &mut self,
        panel: ramflux_desktop_core::mls_group::MlsPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ramflux_desktop_core::mls_group::MlsPanel;
        match panel {
            MlsPanel::Create => {
                self.mls.create.update(cx, |d, cx| d.open(window, cx));
                self.mls.raise_modal(MlsModalLayer::Create);
            }
            MlsPanel::Join => {
                self.mls.join.update(cx, |d, cx| d.open(window, cx));
                self.mls.raise_modal(MlsModalLayer::Join);
            }
            MlsPanel::Info { group_id } => {
                self.mls.info.update(cx, |d, cx| d.open(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::Info, cx);
            }
            MlsPanel::Members { group_id } => {
                self.mls.members.update(cx, |d, cx| d.open(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::Members, cx);
            }
            MlsPanel::Invites { group_id } => {
                self.mls.invites.update(cx, |d, cx| d.open(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::Invites, cx);
            }
            confirm @ (MlsPanel::ConfirmDelete { .. }
            | MlsPanel::ConfirmLeave { .. }
            | MlsPanel::ConfirmRevoke { .. }
            | MlsPanel::ConfirmApprove { .. }
            | MlsPanel::ConfirmDecline { .. }
            | MlsPanel::ConfirmRole { .. }
            | MlsPanel::ConfirmRemove { .. }
            | MlsPanel::ConfirmBan { .. }
            | MlsPanel::ConfirmVoid { .. }
            | MlsPanel::ConfirmSkip { .. }
            | MlsPanel::ConfirmApprovalOff { .. }
            | MlsPanel::ConfirmUnban { .. }
            | MlsPanel::ConfirmTransferOwner { .. }
            | MlsPanel::ConfirmDissolve { .. }
            | MlsPanel::OwnerLeaveChoice { .. }
            | MlsPanel::ConfirmCancelJoin { .. }
            | MlsPanel::ConfirmResetAgent { .. }) => {
                self.mls.confirm.update(cx, |d, cx| d.open(confirm, window, cx));
            }
            MlsPanel::Bans { group_id } => {
                self.mls.admin_aux.update(cx, |d, cx| d.open_bans(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::AdminAux, cx);
            }
            MlsPanel::AgentGroup { group_id } => {
                self.mls.admin_aux.update(cx, |d, cx| d.open_agents(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::AdminAux, cx);
            }
            MlsPanel::Requests { group_id } => {
                self.mls.requests.update(cx, |d, cx| d.open(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::Requests, cx);
            }
            MlsPanel::Settings { group_id } => {
                self.mls.settings.update(cx, |d, cx| d.open(group_id, window, cx));
                self.mls.push_inspector(MlsInspectorLayer::Settings, cx);
            }
            // The admission hint's second action: the agents section. Nothing
            // is created there by opening it.
            MlsPanel::Agents => {
                self.mls.close_inspector_all(window, cx);
                self.mls.confirm.update(cx, |d, cx| d.close(cx));
                self.navigate(WorkspaceRoute::Agents, window, cx);
            }
            MlsPanel::Unreadable { group_id } => self.show_unreadable(&group_id, window, cx),
        }
        cx.notify();
    }

    /// Brings the placeholder row of the messages this device could not read
    /// into view: the older pages it may sit on are asked for through the
    /// existing paging path, one at a time, then the row is scrolled to. The
    /// banner reads "Finding…" meanwhile, and says so when the row is not
    /// there once the pages are in.
    fn show_unreadable(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let moment = ramflux_desktop_core::MomentId::new(format!("mls:{group_id}:undecryptable"));
        self.mls.seek_asked = None;
        self.conversation.update(cx, |field, cx| field.seek(moment, cx));
        self.seek_step(window, cx);
    }

    /// One step of a seek: asks for the next older page while the
    /// placeholder's first position is older than the oldest loaded post and
    /// older posts exist, waits while a page is on its way, and otherwise
    /// tells the conversation that the pages are in.
    fn seek_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use ramflux_desktop_core::mls_group::{HistoryDirection, WarningCode};
        if self.conversation.read(cx).seeking().is_none() {
            return;
        }
        let Some(context) = self.current.clone() else { return };
        let Some(group) = ramflux_desktop_core::mls_group::group_of(&context).map(str::to_owned)
        else {
            self.conversation.update(cx, |field, cx| field.cancel_seek(cx));
            return;
        };
        enum Step {
            Wait,
            Ask(u64),
            Ready,
        }
        let step = {
            let store = self.store.read(cx).store();
            let from = store.mls_warnings(&group).into_iter().find_map(|w| match w {
                WarningCode::Undecryptable { from_log_seq, .. } => *from_log_seq,
                _ => None,
            });
            match (from, store.mls_timeline(&group)) {
                (Some(_), Some(tl)) if tl.older_in_flight => Step::Wait,
                (Some(from), Some(tl)) => match tl.posted.keys().next().copied() {
                    // The same page is not asked for twice: a refused or failed
                    // page ends the seek with what is loaded.
                    Some(oldest)
                        if tl.more_older
                            && from < oldest
                            && self.mls.seek_asked != Some(oldest) =>
                    {
                        Step::Ask(oldest)
                    }
                    _ => Step::Ready,
                },
                _ => Step::Ready,
            }
        };
        match step {
            Step::Wait => {}
            Step::Ask(oldest) => {
                self.mls.seek_asked = Some(oldest);
                IntentRoot::sink(&self.root).scoped(Scope::Context(context)).emit(
                    UiEventKind::MlsHistoryRequested {
                        group_id: group,
                        direction: HistoryDirection::Before(oldest),
                    },
                    window,
                    cx,
                );
            }
            Step::Ready => {
                self.mls.seek_asked = None;
                self.conversation.update(cx, |field, cx| field.seek_ready(cx));
            }
        }
    }

    /// Opens the MLS new-group dialog over the shown screen.
    pub fn open_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_conversation.update(cx, NewConversation::close);
        self.mls.create.update(cx, |dialog, cx| dialog.open(window, cx));
        self.mls.raise_modal(MlsModalLayer::Create);
        cx.notify();
    }

    /// Shows the direct conversation with `participant`, or opens a draft
    /// of a new one when there is none. Focus moves to the composer.
    pub fn open_conversation_with(
        &mut self,
        participant: ParticipantId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = {
            let store = self.store.read(cx).store();
            selectors::contexts_with(store, &participant)
                .into_iter()
                .find(|c| c.kind == ContextKind::Direct)
                .map(|c| c.id.clone())
        };
        if let Some(id) = existing {
            self.select_context(Some(id), window, cx);
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
            return;
        }
        self.new_conversation.update(cx, |draft, cx| draft.open(participant, cx));
        if self.current.take().is_some() {
            self.store.update(cx, |store, cx| store.focus(None, cx));
        }
        let target = self.new_conversation.read(cx).draft().map(|d| DraftTarget {
            context_id: d.context_id.clone(),
            participant_id: d.participant.clone(),
        });
        let sink = NewConversation::sink(&self.new_conversation, &IntentRoot::sink(&self.root));
        let draft = self.new_conversation.clone();
        self.conversation.update(cx, |field, cx| {
            field.set_context(None, cx);
            field.set_draft(Some(draft), cx);
        });
        self.composer.update(cx, |composer, cx| match target {
            Some(target) => composer.set_draft(target, sink, window, cx),
            None => composer.set_sink(None, None, window, cx),
        });
        self.sync_composer(cx);
        self.stack.update(cx, |stack, cx| stack.set_current(None, cx));
        self.evidence.update(cx, |dock, cx| dock.set_context(None, cx));
        self.profile.update(cx, |dock, cx| dock.set_context(None, cx));
        if let Some(open) = self.open_tool
            && self.prefs.pinned != Some(open)
        {
            self.close_dock(window, cx);
        }
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
        cx.notify();
    }

    /// Addresses the composer's next request to `agent` (an AI participant
    /// of the shown conversation) and focuses it.
    pub fn ask_agent(&mut self, agent: ParticipantId, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.ask(agent, window, cx));
    }

    /// Opens the add-contact dialog and moves focus to its field.
    pub fn open_add_contact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.contacts.update(cx, |dock, cx| dock.open_add_dialog(window, cx));
        cx.notify();
    }

    /// Opens the account's built-in personal encrypted Notepad (`conversation.notepad.get`),
    /// unhiding and focusing it immediately even when previously hidden.
    pub fn open_notepad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route != WorkspaceRoute::Messages {
            self.route = WorkspaceRoute::Messages;
            self.stack
                .update(cx, |stack, cx| stack.set_filter(context_stack::ListFilter::Messages, cx));
        }
        IntentRoot::sink(&self.root).scoped(Scope::Panel("workspace".to_owned())).emit(
            UiEventKind::OpenNotepadRequested,
            window,
            cx,
        );
        let existing =
            self.store.read(cx).store().contexts().find(|c| c.is_notepad()).map(|c| c.id.clone());
        if let Some(notepad_id) = existing {
            self.pending_open_notepad = false;
            self.select_context(Some(notepad_id), window, cx);
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
        } else {
            self.pending_open_notepad = true;
        }
        cx.notify();
    }

    fn show_notepad_saved_toast(&mut self, cx: &mut Context<Self>) {
        self.notepad_toast_gen = self.notepad_toast_gen.wrapping_add(1);
        let generation = self.notepad_toast_gen;
        self.notepad_saved_toast = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(3_500)).await;
            let _ = this.update(cx, |this, cx| {
                if this.notepad_toast_gen == generation && this.notepad_saved_toast {
                    this.notepad_saved_toast = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The confirm strip.
    pub fn confirm_strip(&self, cx: &App) -> Entity<ConfirmStrip> {
        self.root.read(cx).confirm_strip().clone()
    }

    /// The open dock tool.
    pub fn open_tool_kind(&self) -> Option<DockTool> {
        self.open_tool
    }

    /// The pinned dock tool.
    pub fn pinned_tool(&self) -> Option<DockTool> {
        self.prefs.pinned
    }

    /// The whole dock layout as the dock engine dumps it (what persists).
    pub fn dock_layout(&self, cx: &App) -> gpui_kit::component::dock::DockAreaState {
        self.dock_area.read(cx).dump(cx)
    }

    /// Shows a context, or nothing. Switching away from a selected context
    /// closes a summoned (unpinned) tool; initial selection keeps it open.
    pub fn select_context(
        &mut self,
        id: Option<ContextId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_visible = false;
        let changed = self.current != id;
        if changed {
            self.minimize_call_stage(cx);
            self.root.update(cx, |root, cx| root.cancel_for_navigation(cx));
        }
        let needs_unhide = id.as_ref().is_some_and(|target| {
            self.store.read(cx).store().context(target).is_some_and(|c| c.hidden)
        });
        if needs_unhide {
            self.unhiding.clone_from(&id);
        }
        let switching = changed && self.current.is_some();
        self.current = id.clone();
        self.new_conversation.update(cx, NewConversation::close);
        self.conversation.update(cx, |field, cx| field.set_draft(None, cx));
        let sink =
            id.as_ref().map(|id| IntentRoot::sink(&self.root).scoped(Scope::Context(id.clone())));
        if needs_unhide && let Some(target_id) = &id {
            IntentRoot::sink(&self.root).scoped(Scope::Panel("workspace".to_owned())).emit(
                UiEventKind::ContextHideRequested { context_id: target_id.clone(), hidden: false },
                window,
                cx,
            );
        }
        if changed {
            self.store.update(cx, |store, cx| store.focus(id.as_ref(), cx));
            if let Some(id) = &id {
                self.read_identity(id, false, cx);
            }
        }
        self.conversation.update(cx, |field, cx| field.set_context(id.clone(), cx));
        if let Some(id) = &id {
            if changed {
                self.mls_opened(id, window, cx);
            } else {
                self.mls_mark_read(window, cx);
            }
        }
        self.sync_composer(cx);
        self.composer.update(cx, |composer, cx| composer.set_sink(id.clone(), sink, window, cx));
        self.stack.update(cx, |stack, cx| stack.set_current(id.clone(), cx));
        self.evidence.update(cx, |dock, cx| dock.set_context(id.clone(), cx));
        self.profile.update(cx, |dock, cx| dock.set_context(id, cx));
        if switching
            && let Some(open) = self.open_tool
            && self.prefs.pinned != Some(open)
        {
            self.close_dock(window, cx);
        }
        cx.notify();
    }

    /// Opening a direct conversation reads its security and its peer's
    /// identity state (read only: nothing is accepted or sent).
    ///
    /// When `force` is false and cached identity & security state for
    /// `(context, participant_id)` are already present and fresh within
    /// [`IDENTITY_READ_FRESHNESS`] with unchanged identity/epoch generations,
    /// redundant RPCs are skipped.
    fn read_identity(&mut self, context: &ContextId, force: bool, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let (scope, peer, cached_present, identity_gen, security_epoch, context_epoch) = {
            let handle = self.store.read(cx);
            let store = handle.store();
            let scope = (handle.active_account().cloned(), store.mls_epoch());
            let ctx = store.context(context).filter(|c| c.kind == ContextKind::Direct);
            let Some(participant_id) =
                ctx.and_then(|_| ramflux_desktop_core::call_peer(store, context))
            else {
                return;
            };
            let cached_present =
                store.security(context).is_some() && store.participant(&participant_id).is_some();
            let identity_gen = store.identity_change_gen(&participant_id);
            let security_epoch = store.security(context).map(|s| s.epoch);
            let context_epoch = ctx.and_then(|c| c.epoch);
            (scope, participant_id, cached_present, identity_gen, security_epoch, context_epoch)
        };
        if scope != self.identity_freshness_scope {
            self.identity_freshness_scope = scope;
            self.identity_freshness.clear();
        }
        let key = (context.clone(), peer.clone());
        if !force
            && cached_present
            && let Some(entry) = self.identity_freshness.get(&key)
            && entry.identity_gen == identity_gen
            && entry.context_epoch == context_epoch
            && (entry.security_epoch.is_none() || entry.security_epoch == security_epoch)
            && now.saturating_duration_since(entry.fetched_at) < IDENTITY_READ_FRESHNESS
        {
            return;
        }
        self.identity_freshness.insert(
            key,
            IdentityFreshness { fetched_at: now, identity_gen, security_epoch, context_epoch },
        );
        let context_id = context.clone();
        self.store.update(cx, |store, cx| {
            store.dispatch(
                ramflux_desktop_core::Intent::human(
                    ramflux_desktop_core::IntentKind::ReadIdentityState { participant_id: peer },
                ),
                cx,
            );
            store.dispatch(
                ramflux_desktop_core::Intent::human(
                    ramflux_desktop_core::IntentKind::ReadConversationSecurity { context_id },
                ),
                cx,
            );
        });
    }

    /// Tells the composer what the backend cannot do in the shown context
    /// (or why the draft cannot start its conversation yet).
    fn sync_composer(&mut self, cx: &mut Context<Self>) {
        let unavailable = {
            let store = self.store.read(cx).store();
            let draft = self.new_conversation.read(cx);
            let kind = self.current.as_ref().and_then(|id| store.context(id)).map(|c| c.kind);
            let in_context = |method: &str| {
                kind.and_then(|kind| {
                    crate::i18n::unsupported(store, &methods::in_context(method, kind))
                })
            };
            let gate_reason = schema_gate::active(self.store.read(cx))
                .and_then(|(_, gate)| schema_gate::composer_reason(gate));
            composer::Unavailable {
                message: gate_reason.or_else(|| {
                    if draft.is_open() {
                        draft.blocked(store)
                    } else {
                        in_context(methods::SEND_MESSAGE)
                    }
                }),
                task: crate::i18n::unsupported(store, methods::TASK_START),
                attach: in_context(methods::ATTACH_OBJECT)
                    .or_else(|| crate::i18n::unsupported(store, methods::ATTACH_OBJECT)),
            }
        };
        self.composer.update(cx, |composer, cx| composer.set_unavailable(unavailable, cx));
    }

    /// Keeps the current context valid: when it disappears (or none is
    /// chosen yet) the first stacked context, else the first visible context, is shown.
    fn ensure_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_conversation.read(cx).is_open() {
            return;
        }
        let store = self.store.read(cx).store();
        if self.current.as_ref().is_some_and(|id| {
            store.context(id).is_some_and(|c| !c.hidden || self.unhiding.as_ref() == Some(id))
        }) {
            return;
        }
        let next = selectors::context_stack(store)
            .into_iter()
            .next()
            .or_else(|| store.contexts().find(|c| !c.archived && !c.hidden).map(|c| c.id.clone()));
        if next != self.current {
            let list_visible = self.list_visible;
            self.select_context(next, window, cx);
            self.list_visible = list_visible;
            cx.notify();
        }
    }

    /// "Take me to what needs me": moves to the next attention item after
    /// the highlighted one, across contexts and accounts, switching the
    /// rendered account when the next item lives in another one.
    pub fn go_to_needs_me(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.minimize_call_stage(cx);
        let (items, active) = {
            let handle = self.store.read(cx);
            (handle.attention_across_accounts(), handle.active_account().cloned())
        };
        let highlighted = self.conversation.read(cx).highlighted().cloned();
        let Some(next) = next_attention(&items, active.as_ref(), highlighted.as_ref()) else {
            return;
        };
        if active.as_ref() != Some(&next.account) {
            self.store.update(cx, |store, cx| store.set_active_account(&next.account, cx));
        }
        if self.current.as_ref() != Some(&next.item.context_id) {
            self.select_context(Some(next.item.context_id.clone()), window, cx);
        }
        let moment = next.item.moment_id.clone();
        self.conversation.update(cx, |field, cx| {
            field.focus_moment(&moment, cx);
            field.focus_highlighted(window, cx);
        });
    }

    /// The pin command for the current context.
    ///
    /// Takes the entity: the field emits through the root sink, and the
    /// workspace must not be borrowed while it does.
    pub fn toggle_pin(workspace: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let field = workspace.read(cx).conversation.clone();
        field.update(cx, |field, cx| field.toggle_pin(window, cx));
    }

    fn panel_id(&self, tool: DockTool, cx: &App) -> Option<gpui_kit::component::dock::PanelId> {
        self.tools.iter().find(|slot| slot.tool == tool).map(|slot| slot.handle.panel_id(cx))
    }

    /// Opens a tool (summoned), selecting its tab.
    pub fn open_tool(&mut self, tool: DockTool, window: &mut Window, cx: &mut Context<Self>) {
        self.minimize_call_stage(cx);
        if tool == DockTool::Approvals && self.store.read(cx).active_account().is_some() {
            self.store.update(cx, |store, cx| {
                store.dispatch(
                    ramflux_desktop_core::Intent::human(
                        ramflux_desktop_core::IntentKind::AgentApprovalsRefresh,
                    ),
                    cx,
                );
            });
        }
        if tool == DockTool::Contacts
            && let Some(context) = self.current.clone()
        {
            self.read_identity(&context, true, cx);
        }
        let panel = self.panel_id(tool, cx);
        self.dock_area.update(cx, |area, cx| {
            if !area.is_dock_open(DockPlacement::Right) {
                area.toggle_dock(DockPlacement::Right, window, cx);
            }
            if let Some(panel) = panel {
                area.select_panel(panel, window, cx);
            }
        });
        self.open_tool = Some(tool);
        // Shown before the next paint (a pinned tool restored at launch too).
        for slot in &self.tools {
            slot.panel.update(cx, |panel, _| panel.set_shown(slot.tool == tool));
        }
        cx.notify();
    }

    fn close_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock_area.update(cx, |area, cx| {
            if area.is_dock_open(DockPlacement::Right) {
                area.toggle_dock(DockPlacement::Right, window, cx);
            }
        });
        self.open_tool = None;
        cx.notify();
    }

    /// Opens a tool, or closes it when it is already open.
    pub fn toggle_tool(&mut self, tool: DockTool, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_tool == Some(tool) {
            self.close_dock(window, cx);
        } else {
            self.open_tool(tool, window, cx);
        }
    }

    /// The keyboard path to a tool: opens it and moves focus into its panel
    /// (Escape closes it again), or closes it and returns to the composer.
    pub fn toggle_tool_with_focus(
        &mut self,
        tool: DockTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_tool == Some(tool) {
            self.close_dock(window, cx);
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
            return;
        }
        self.open_tool(tool, window, cx);
        if let Some(slot) = self.tools.iter().find(|slot| slot.tool == tool) {
            let focus = slot.panel.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
    }

    /// Retained conversation list, including its virtualized directory snapshot.
    pub fn conversation_list(&self) -> &Entity<ContextStack> {
        &self.stack
    }

    /// Shows the `ix`-th context of the stack (secondary-1 to secondary-6)
    /// and moves focus to the composer.
    pub fn select_stack_entry(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let store = self.store.read(cx).store();
            self.stack.read(cx).entry_ids(store).into_iter().nth(ix)
        };
        let Some(id) = target else { return };
        self.select_context(Some(id), window, cx);
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Pins a tool (it stays open across contexts and launches) or unpins it.
    pub fn toggle_pinned(&mut self, tool: DockTool, cx: &mut Context<Self>) {
        self.prefs.pinned = if self.prefs.pinned == Some(tool) { None } else { Some(tool) };
        self.prefs_store.save(&self.prefs);
        self.sync_pins(cx);
        cx.notify();
    }

    fn sync_pins(&mut self, cx: &mut Context<Self>) {
        let pinned = self.prefs.pinned;
        for slot in &self.tools {
            slot.panel.update(cx, |panel, cx| panel.set_pinned(pinned == Some(slot.tool), cx));
        }
    }

    /// Submits an intent proposed by an agent participant (developer panel,
    /// tests). It follows the same policy and never carries a confirmation.
    pub fn submit_agent_intent(
        &mut self,
        agent: ParticipantId,
        kind: IntentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.root.update(cx, |root, cx| root.submit_agent(agent, kind, window, cx));
    }
}

fn dock_sink(sink: &EventSink, tool: DockTool) -> EventSink {
    sink.scoped(Scope::Panel(tool.scope_name()))
}

/// The attention item after the highlighted one (wrapping), or the first.
pub fn next_attention<'a>(
    items: &'a [AccountAttention],
    active: Option<&ramflux_desktop_core::AccountId>,
    highlighted: Option<&ramflux_desktop_core::MomentId>,
) -> Option<&'a AccountAttention> {
    let position = items.iter().position(|entry| {
        Some(&entry.account) == active && Some(&entry.item.moment_id) == highlighted
    });
    match position {
        Some(ix) => items.get((ix + 1) % items.len()),
        None => items.first(),
    }
}

impl Workspace {
    /// The banner shown while the rendered account's secure sessions are
    /// being re-established after a full restore (sending is refused by
    /// the daemon meanwhile; history and files stay readable). It stays
    /// until the daemon announces them ready.
    fn secure_sessions_banner(&self, cx: &App) -> Option<gpui_kit::AnyElement> {
        let handle = self.store.read(cx);
        let store = handle.store();
        let account = handle.active_account().cloned().or_else(|| {
            store
                .accounts()
                .find(|a| a.lock_state == ramflux_desktop_core::LockState::Unlocked)
                .map(|a| a.id.clone())
        })?;
        let reestablishing = store.account(&account)?.secure_sessions
            == ramflux_desktop_core::SecureSessions::Reestablishing;
        reestablishing.then(|| {
            gpui_kit::div()
                .id("secure-sessions-banner")
                .test_support()
                .px(space(3.))
                .pt(space(3.))
                .child(
                    Alert::warning(
                        "secure-sessions-alert",
                        crate::i18n::tr("secure_sessions.reestablishing"),
                    )
                    .small(),
                )
                .into_any_element()
        })
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The tool switcher lives in the conversation header while no tool
        // is open, and in the open panel's header otherwise (design H01).
        let open_tool = self.open_tool;
        self.conversation.update(cx, |conversation, _| conversation.set_open_tool(open_tool));
        let rail = {
            let store = self.store.read(cx).store();
            DockTool::rail(store, self.current.as_ref().and_then(|id| store.context(id)))
        };
        for slot in &self.tools {
            let shown = open_tool == Some(slot.tool);
            slot.panel.update(cx, |panel, _| {
                panel.set_shown(shown);
                panel.set_rail(rail.clone());
            });
        }
        let gate = schema_gate::active(self.store.read(cx));
        let blocking =
            gate.as_ref().filter(|(_, gate)| gate.blocks_view()).map(|(account, gate)| {
                let handle = self.store.read(cx);
                let other = handle.accounts().find(|id| *id != account).cloned();
                schema_gate::blocking(*gate, other, self.store.downgrade(), cx)
            });
        let scaled_width = f32::from(window.viewport_size().width) / f32::from(window.rem_size());
        let compact = scaled_width < 800.0 / 15.0;
        let show_list = !compact || self.list_visible;
        let show_detail = !compact || !self.list_visible;
        // Breakpoints 640 / 800 / 1024: compact alternates list and detail;
        // the list narrows below 1024 and otherwise keeps the design's
        // 264 px (boards 02 and 11B).
        let list_width = if scaled_width < 1024.0 / 15.0 {
            224.0 / 15.0
        } else {
            ramflux_desktop_navigation::theme::SECTION_REM
        };
        let section_detail = if show_detail { self.section_detail(window, cx) } else { None };
        // Design B38: the banner sits under the chat header when the
        // conversation is shown; on a section page at the foot of its pane,
        // never in the window's drag region.
        let banner_in_conversation = show_detail && section_detail.is_none() && blocking.is_none();
        // A section page has no conversation to draw the confirm strip: it
        // sits at the foot of the pane, above the banner.
        let section_strip = {
            let root = self.root.read(cx);
            (section_detail.is_some() && root.host() == ConfirmHost::Workspace)
                .then(|| root.confirm_strip().clone())
        };
        let status_view = self.status.clone().map(gpui_kit::AnyView::from);
        self.conversation.update(cx, |conversation, _| {
            conversation.set_status(status_view.clone().filter(|_| banner_in_conversation));
        });
        let list_pane = self.section_list(cx);
        let rail = self.navigation_rail(cx);
        let contacts_dialog = self.contacts.update(cx, |dock, cx| dock.dialog(cx));
        let identity_dialog = identity_change::element(&self.identity_sheet);
        self.mls.prune_closed_inspectors(cx);
        let top_inspector = self.mls.inspector_stack.last().copied();
        let inspector_can_go_back = self.mls.inspector_stack.len() > 1;
        if let Some(layer) = top_inspector {
            self.mls.set_inspector_can_go_back(layer, inspector_can_go_back, cx);
        }
        let dock_inspector_inline = !compact && scaled_width >= 1024.0 / 15.0;
        let inspector_panel = top_inspector.map(|layer| {
            gpui_kit::div()
                .id("mls-inspector-drawer")
                .test_support()
                .h_full()
                .flex_none()
                .when(!dock_inspector_inline, |panel| {
                    panel.absolute().top_0().bottom_0().inset_end(px(0.)).shadow_lg()
                })
                .child(self.mls.inspector_view(layer))
        });
        let call_stage_shown = self.call_ui.read(cx).stage_visible(cx);
        h_flex()
            .id("workspace")
            .relative()
            .test_support()
            .key_context("Workspace")
            .on_action(cx.listener(
                |this, _: &crate::actions::FocusConversationSearch, window, cx| {
                    this.show_list(window, cx)
                },
            ))
            .on_action(cx.listener(|this, _: &crate::actions::ShowConversationList, window, cx| {
                this.show_list(window, cx)
            }))
            .track_focus(&self.focus_handle)
            .items_stretch()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(rail)
            .when(show_list, |row| {
                row.child(
                    gpui_kit::div()
                        .id("section-list")
                        .test_support()
                        .h_full()
                        .min_w_0()
                        .when(compact, |pane| pane.flex_1())
                        .when(!compact, |pane| pane.w(gpui_kit::rems(list_width)).flex_none())
                        // While the list stands alone (compact), the
                        // status banner heads it instead of the detail.
                        .flex()
                        .flex_col()
                        .when(!show_detail, |pane| pane.child(self.call_bar.clone()))
                        .child(gpui_kit::div().flex_1().min_h_0().child(list_pane))
                        // Compact list alone: the banner at its foot.
                        .when(!show_detail, |pane| pane.children(self.status.clone())),
                )
            })
            .when(show_detail, |row| {
                row.child(
                    gpui_kit::component::v_flex()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .when(compact, |detail| {
                            detail.child(
                                gpui_kit::component::button::Button::new("back-to-list")
                                    .ghost()
                                    .small()
                                    .label(crate::i18n::tr("navigation.back"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_list(window, cx)
                                    })),
                            )
                        })
                        .children(gate.and_then(|(_, gate)| schema_gate::banner(gate)))
                        .children(self.secure_sessions_banner(cx))
                        .child(self.call_bar.clone())
                        .child(gpui_kit::div().flex_1().min_h_0().child(
                            match (blocking, section_detail) {
                                (Some(screen), _) => screen,
                                (None, Some(detail)) => detail,
                                (None, None) => self.dock_area.clone().into_any_element(),
                            },
                        ))
                        .children(section_strip)
                        // A section page: the banner at the foot of the pane.
                        .when(!banner_in_conversation, |col| col.children(self.status.clone())),
                )
            })
            .when(call_stage_shown, |ws| {
                ws.child(
                    gpui_kit::div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .inset_start(gpui_kit::rems(ramflux_desktop_navigation::theme::RAIL_REM))
                        .inset_end(px(0.))
                        .child(self.call_stage.clone()),
                )
            })
            .child(
                gpui_kit::div()
                    .absolute()
                    .top_3()
                    .inset_end(gpui_kit::rems(0.75))
                    .child(self.incoming_call.clone()),
            )
            // Single non-stacking right-side Group Inspector drawer (no scrim).
            .children(inspector_panel)
            // Modal dialogs cover the whole workspace.
            .children(contacts_dialog)
            .child(identity_dialog)
            // Centered MLS modal dialogs (`Create`, `Join`); confirmation above all.
            .children(self.mls.modal_order.iter().map(|layer| self.mls.modal_view(*layer)))
            .child(self.mls.confirm.clone())
            .children(crate::moments::reaction_bar::render_modal_picker(window, cx))
            .when(self.notepad_saved_toast, |ws| {
                let palette = ramflux_desktop_navigation::palette(cx);
                let label = crate::i18n::tr("notepad.saved_toast");
                ws.child(
                    gpui_kit::div()
                        .id("notepad-saved-toast")
                        .test_support()
                        .role(gpui_kit::Role::Status)
                        .aria_label(label.clone())
                        .absolute()
                        .bottom(px(84.0))
                        .inset_end(px(24.0))
                        .px(space(3.))
                        .py(space(2.))
                        .rounded_full()
                        .bg(palette.overlay)
                        .border_1()
                        .border_color(palette.overlay_border)
                        .shadow_lg()
                        .flex()
                        .items_center()
                        .gap(space(2.))
                        .child(crate::assets::notepad_svg(16.0, crate::style::active_accent(cx)))
                        .child(
                            gpui_kit::div()
                                .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text)
                                .child(label),
                        ),
                )
            })
    }
}

mod networking_header;
mod schema_gate;
