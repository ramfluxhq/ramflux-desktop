// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Inline moment rows of the conversation field.
//!
//! A [`MomentRow`] is a read-only presentation snapshot built from the store
//! (the moment plus everything it references). [`MomentView`] renders it with
//! the row chrome (day header, author, local time, lifecycle) and dispatches
//! the body to the renderer for its kind. Every [`MomentKind`] has a
//! renderer; bodies expand and collapse in place.
//!
//! Rows emit UI events through the moment-scoped [`EventSink`] they are given
//! and read view-local state ([`RowState`]) owned by the conversation field;
//! they never touch the store.

pub mod call;
pub mod card;
mod conflict;
mod contact;
pub mod grant_failure;
mod handoff;
mod identity;
mod intervention;
pub(crate) mod markdown;
mod message;
pub(crate) use message::VIDEO_OPEN_PULL_BLOCK;
pub(crate) mod message_bubble;
pub(crate) mod message_text;
pub(crate) mod mls_group;
mod name_change;
mod notice;
mod object_transfer;
mod privacy;
pub mod reaction_bar;
pub(crate) mod reply_quote;
mod task_event;
mod task_progress;
mod task_status;
pub mod voice_note;

use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style, text_caption};
use std::collections::BTreeMap;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::ThemeStyled as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::DiffState;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, FocusHandle, IntoElement, Role, SharedString, Window, div};
use ramflux_desktop_core::projection::messages::Mutation;
use ramflux_desktop_core::{
    Actor, AuditEntry, Call, Grant, GrantId, Lifecycle, Moment, MomentId, MomentKind, Object,
    ObjectId, Participant, ParticipantId, Scope, Store, Task, UiEventKind, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};

use crate::bubble::EventSink;
use crate::i18n;
use crate::ids::domain_id;

pub use conflict::compare_patch as conflict_patch;
pub use intervention::{DECISION_BLOCK, DETAILS_BLOCK};
pub use object_transfer::save_with_dialog;

/// Everything a moment references, resolved from the store.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowRefs {
    /// Remaining scheduled retry time, derived from the session monotonic clock.
    pub send_retry_ms: Option<u64>,
    /// For a reply: the start of the message it answers, when that text is
    /// in memory.
    pub reply_excerpt: Option<String>,
    /// Replied-to author and availability from this same conversation.
    pub reply_author: Option<SharedString>,
    /// The source target is a tombstone.
    pub reply_deleted: bool,
    /// The target exists in the current conversation and can be located.
    pub reply_available: bool,
    /// Grants referenced by an intervention, approval blocks or task steps.
    pub grants: BTreeMap<GrantId, Grant>,
    /// Objects referenced by a transfer, an attachment or a conflict.
    pub objects: BTreeMap<ObjectId, Object>,
    /// The task a progress moment presents.
    pub task: Option<Task>,
    /// Participants the payload names (targets, devices, requesters).
    pub people: BTreeMap<ParticipantId, Participant>,
    /// Audit records about the moment or its grants, oldest first.
    pub audit: Vec<AuditEntry>,
    /// For an intervention whose grant a task step owns: that step. The
    /// decision then renders only inside the task (one moment, one place).
    pub owner: Option<OwningStep>,
    /// For a task whose step asks for a choice or an input: the surface
    /// moment where the user answers (the task only points there).
    pub decision_surface: Option<MomentId>,
    /// For a task with a result surface: its moment.
    pub result_surface: Option<MomentId>,
    /// For a failed or cancelled task without a result: how it ended and
    /// who ended it, and whether that was the local user.
    pub ending: Option<(selectors::TaskEnding, bool)>,
    /// The call a call record presents.
    pub call: Option<Call>,
    /// For an ended call: whether a call back could be placed now.
    pub call_back: bool,
    /// For a call record: the peer whose identity change is not accepted,
    /// so a call back opens the identity change sheet first.
    pub call_changed: Option<ParticipantId>,
    /// For a posted MLS group moment: its wire `post_id` (used by reactions and deletes).
    pub mls_post_id: Option<String>,
    /// Whether the local account is an owner or administrator of this MLS group.
    pub mls_is_admin: bool,
    /// Whether this MLS group is read-only (dissolved, left, removed, or banned).
    pub mls_read_only: bool,
    /// For an own post of an MLS group that is being deleted for everyone.
    pub mls_deleting: bool,
    /// For an own post of an MLS group whose delete was refused: the code.
    pub mls_delete_error: Option<String>,
    /// The group is temporarily rate-limited: Retry is off until the cooldown ends.
    pub mls_locked: bool,
    /// A download may be paused (the local service has the download form of
    /// the pause).
    pub download_pause: bool,
    /// Replying to this message is gated by the backend for its conversation kind.
    pub reply_gated: bool,
    /// Editing this message is gated by the backend for its conversation kind.
    pub edit_gated: bool,
    /// Reacting to this message is gated by the backend for its conversation kind.
    pub react_gated: bool,
    /// Deleting this message is gated by the backend for its conversation kind.
    pub delete_gated: bool,
    /// Set when a downloaded sticker's on-disk bytes failed image header sniffing
    /// (anti-spoofing guard: falls back to standard image/file rendering).
    pub sticker_bytes_rejected: bool,
    /// Set when an active or connecting 1:1 voice/video call is running.
    pub in_active_call: bool,
    /// Set when the `Ready` voice message transcript of this row is collapsed locally.
    pub voice_transcript_collapsed: bool,
    /// Resolved human/AI reactor display labels per emoji token for attribution tooltips.
    pub reaction_actors: BTreeMap<String, Vec<String>>,
}

/// The task step an intervention belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningStep {
    /// The task progress moment.
    pub moment_id: MomentId,
    /// Task title.
    pub title: String,
    /// One-based step number, for display.
    pub number: usize,
    /// Step label.
    pub label: String,
}

impl RowRefs {
    /// Display name of a referenced participant, else its short id.
    pub fn name(&self, id: &ParticipantId) -> SharedString {
        self.people.get(id).map_or_else(|| id.short().into(), |p| p.display.clone().into())
    }
}

/// Audit records by subject (moment or grant id) with their position in
/// the store's audit trail, built once per refresh instead of per row.
#[derive(Debug, Default)]
pub struct AuditIndex<'a> {
    by_subject: BTreeMap<&'a str, Vec<(usize, &'a AuditEntry)>>,
}

impl<'a> AuditIndex<'a> {
    /// Indexes the store's audit trail.
    pub fn new(store: &'a Store) -> Self {
        let mut by_subject: BTreeMap<&str, Vec<(usize, &AuditEntry)>> = BTreeMap::new();
        for (ix, entry) in store.audit().iter().enumerate() {
            by_subject.entry(entry.subject.as_str()).or_default().push((ix, entry));
        }
        Self { by_subject }
    }

    /// Records about any of `subjects`, oldest first.
    fn about<'s>(&self, subjects: impl Iterator<Item = &'s str>) -> Vec<AuditEntry> {
        let mut found: Vec<(usize, &AuditEntry)> =
            subjects.filter_map(|s| self.by_subject.get(s)).flatten().copied().collect();
        found.sort_by_key(|(ix, _)| *ix);
        found.dedup_by_key(|(ix, _)| *ix);
        found.into_iter().map(|(_, entry)| entry.clone()).collect()
    }
}

/// Presentation snapshot of one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct MomentRow {
    /// The moment.
    pub moment: Moment,
    /// A message's text while its body is in memory; `None` shows a
    /// placeholder and asks the source for it again.
    pub body: Option<SharedString>,
    /// Display name of the origin participant.
    pub author: SharedString,
    /// The warning on the author's name, if its name could pass for
    /// another principal's (shown with the author's full id in the row
    /// header), and whether it is only a mixed-script name.
    pub author_warning: Option<(crate::identity::NameWarning, bool)>,
    /// Resolved references.
    pub refs: RowRefs,
    /// Day header shown above the first moment of a local day.
    pub day_header: Option<SharedString>,
    /// The local user wrote it (receipts are shown on outbound messages).
    pub outbound: bool,
    /// For a surface: the card the runtime holds, and the surface's actions.
    pub card: Option<card::CardSnapshot>,
}

impl MomentRow {
    /// Builds the snapshot for `moment`; `me` is the local user's participant.
    pub fn build(store: &Store, moment: &Moment, me: Option<&ParticipantId>) -> Self {
        Self::build_with(store, moment, me, &AuditIndex::new(store))
    }

    /// [`MomentRow::build`] with an audit index shared across many rows.
    pub fn build_with(
        store: &Store,
        moment: &Moment,
        me: Option<&ParticipantId>,
        audit: &AuditIndex<'_>,
    ) -> Self {
        let origin = store.participant(&moment.origin);
        let author = origin.map_or_else(
            || SharedString::from(moment.origin.short()),
            |p| p.display.clone().into(),
        );
        // A member of an MLS group with no name reads "Member" (never blank).
        let author = if author.is_empty() && is_mls(moment) {
            crate::i18n::tr("group.member.unnamed")
        } else {
            author
        };
        let author_warning = origin.and_then(|p| {
            let mixed_only = p.name_warnings.confusable_with.is_none();
            crate::identity::name_warning_of(p).map(|warning| (warning, mixed_only))
        });
        let body = match &moment.kind {
            MomentKind::Message(_) => {
                store.bodies().get(&moment.id).map(|text| SharedString::from(text.clone()))
            }
            _ => None,
        };
        let author_for_card = author.clone();
        Self {
            moment: moment.clone(),
            body,
            author,
            author_warning,
            refs: refs(store, moment, audit),
            day_header: None,
            outbound: me == Some(&moment.origin)
                || ramflux_desktop_core::is_notepad_id(&moment.context_id),
            card: card::CardSnapshot::of(store, moment, author_for_card),
        }
    }

    /// A message whose text is not in memory (evicted or dropped on lock).
    pub fn is_missing_body(&self) -> bool {
        matches!(&self.moment.kind, MomentKind::Message(p) if !p.tombstone) && self.body.is_none()
    }
}

/// Whether `moment` belongs to an MLS group.
fn is_mls(moment: &Moment) -> bool {
    moment.context_id.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
}

/// Whether `row` should render in chromeless transparent sticker mode
/// (`STICKER-MEDIA-SPEC-01` §3).
pub(crate) fn is_chromeless_sticker(
    row: &MomentRow,
    payload: &ramflux_desktop_core::MessagePayload,
) -> bool {
    !row.refs.sticker_bytes_rejected
        && ramflux_desktop_core::is_sticker_message(row.body.as_deref(), payload)
}

/// Bounded cache of downloaded sticker header sniffs so `MomentRow::build_with`
/// NEVER performs filesystem I/O on the GPUI UI thread.
const STICKER_VERIFY_CAPACITY: usize = 512;

#[derive(Default)]
struct StickerVerifyCache {
    results: std::collections::BTreeMap<(ObjectId, String), bool>,
    order: std::collections::VecDeque<(ObjectId, String)>,
    in_flight: std::collections::BTreeSet<(ObjectId, String)>,
}

static STICKER_VERIFY_CACHE: parking_lot::Mutex<StickerVerifyCache> =
    parking_lot::Mutex::new(StickerVerifyCache {
        results: std::collections::BTreeMap::new(),
        order: std::collections::VecDeque::new(),
        in_flight: std::collections::BTreeSet::new(),
    });

/// Returns the cached sticker header verification result (`Some(true)` = valid
/// PNG/static WebP, `Some(false)` = rejected, `None` = not yet verified).
/// Pure in-memory lookup; never opens a file.
pub(crate) fn cached_sticker_verification(object_id: &ObjectId, path: &str) -> Option<bool> {
    STICKER_VERIFY_CACHE.lock().results.get(&(object_id.clone(), path.to_owned())).copied()
}

/// Marks `(object_id, path)` as in-flight for background verification; returns
/// `true` if the caller should spawn the background sniff (not cached and not
/// already in-flight).
pub(crate) fn claim_sticker_verification(object_id: &ObjectId, path: &str) -> bool {
    let key = (object_id.clone(), path.to_owned());
    let mut cache = STICKER_VERIFY_CACHE.lock();
    if cache.results.contains_key(&key) || cache.in_flight.contains(&key) {
        return false;
    }
    cache.in_flight.insert(key);
    true
}

/// Sniffs up to 21 header bytes of a downloaded sticker file on a background
/// thread and caches the result. Returns `false` if the file exists and is
/// neither PNG nor static WebP.
pub(crate) fn verify_sticker_file_blocking(object_id: ObjectId, path: String) -> bool {
    let ok = downloaded_sticker_bytes_ok(&path);
    let key = (object_id, path);
    let mut cache = STICKER_VERIFY_CACHE.lock();
    cache.in_flight.remove(&key);
    if !cache.results.contains_key(&key) {
        while cache.order.len() >= STICKER_VERIFY_CAPACITY {
            if let Some(evicted) = cache.order.pop_front() {
                cache.results.remove(&evicted);
            }
        }
        cache.order.push_back(key.clone());
    }
    cache.results.insert(key, ok);
    ok
}

/// Sniffs up to 21 header bytes of a downloaded sticker file on disk.
/// Must ONLY be called from a background thread (never the GPUI UI thread).
/// Returns `false` if the file exists and is neither PNG nor static WebP.
fn downloaded_sticker_bytes_ok(path: &str) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return true;
    };
    let mut header = [0_u8; 21];
    let mut filled = 0;
    while filled < header.len() {
        match file.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return false,
        }
    }
    let bytes = &header[..filled];
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return true;
    }
    if bytes.len() >= 21 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return match &bytes[12..16] {
            b"VP8 " | b"VP8L" => true,
            b"VP8X" => bytes[20] & 0x02 == 0,
            _ => false,
        };
    }
    false
}

fn refs(store: &Store, moment: &Moment, audit: &AuditIndex<'_>) -> RowRefs {
    let mut refs = RowRefs::default();
    let grant = |id: &GrantId, refs: &mut RowRefs| {
        if let Some(g) = store.grant(id) {
            refs.grants.insert(id.clone(), g.clone());
        }
    };
    let object = |id: &ObjectId, refs: &mut RowRefs| {
        if let Some(o) = store.object(id) {
            refs.objects.insert(id.clone(), o.clone());
        }
    };
    let people: Vec<&ParticipantId> = match &moment.kind {
        MomentKind::Message(p) => {
            populate_mls_post_refs(store, moment, &mut refs);
            refs.download_pause = store
                .unsupported_reason(ramflux_desktop_core::methods::OBJECT_PAUSE_DOWNLOAD)
                .is_none();
            populate_mutation_gates(store, moment, &mut refs);
            refs.in_active_call = voice_note::store_has_live_call(store);
            refs.voice_transcript_collapsed =
                store.is_voice_transcript_collapsed(&moment.context_id, &moment.id);
            if let Some(id) = &p.attachment {
                object(id, &mut refs);
            }
            if let Some(vn) = &p.voice_note {
                object(&vn.object_id, &mut refs);
            }
            for media in &p.media {
                object(&media.object_id, &mut refs);
            }
            if let [single] = p.media.as_slice()
                && ramflux_desktop_core::is_sticker_attachment(single)
                && let Some(obj) = refs.objects.get(&single.object_id)
                && matches!(obj.transfer, ramflux_desktop_core::TransferState::Complete)
                && let Some(path) = obj.local_path.as_deref()
                && cached_sticker_verification(&single.object_id, path) == Some(false)
            {
                refs.sticker_bytes_rejected = true;
            }
            refs.reaction_actors = resolve_reaction_actors(store, moment, &p.reactions);
            resolve_reply_refs(store, moment, p.reply_to.as_ref(), &mut refs);
            Vec::new()
        }
        MomentKind::AgentSurface(p) => {
            if is_mls(moment) {
                populate_mls_post_refs(store, moment, &mut refs);
            }
            populate_mutation_gates(store, moment, &mut refs);
            refs.reaction_actors = resolve_reaction_actors(store, moment, &p.reactions);
            resolve_reply_refs(store, moment, p.reply_to.as_ref(), &mut refs);
            Vec::new()
        }
        MomentKind::ObjectTransfer(p) => {
            object(&p.object_id, &mut refs);
            Vec::new()
        }
        MomentKind::Intervention(p) => {
            grant(&p.grant_id, &mut refs);
            refs.owner = selectors::owning_task_step(store, &p.grant_id).and_then(|owner| {
                let task = store.task(&owner.task_id)?;
                let step = task.steps.get(owner.step)?;
                Some(OwningStep {
                    moment_id: owner.moment_id,
                    title: task.title.clone(),
                    number: owner.step + 1,
                    label: step.label.clone(),
                })
            });
            Vec::new()
        }
        MomentKind::Conflict(p) => {
            object(&p.object_id, &mut refs);
            Vec::new()
        }
        MomentKind::TaskProgress(p) => {
            refs.task = store.task(&p.task_id).cloned();
            let steps: Vec<GrantId> =
                refs.task.iter().flat_map(|t| t.step_grants().cloned()).collect();
            for id in &steps {
                grant(id, &mut refs);
            }
            refs.decision_surface = selectors::task_decision_surface(store, moment).cloned();
            refs.result_surface = refs
                .task
                .as_ref()
                .and_then(|t| t.result_ref.as_ref())
                .and_then(|s| store.surface_moment(s))
                .cloned();
            refs.ending =
                refs.task.as_ref().and_then(|t| selectors::task_ending(store, t)).map(|ending| {
                    let mine = selectors::self_participant(store).as_ref() == Some(&ending.by);
                    (ending, mine)
                });
            let mut people = refs
                .task
                .as_ref()
                .map(|t| match &t.requester {
                    Actor::Agent(id) | Actor::Member(id) => vec![&t.assignee, id],
                    Actor::Human => vec![&t.assignee],
                })
                .unwrap_or_default();
            if let Some((ending, _)) = &refs.ending {
                people.push(&ending.by);
            }
            people
        }
        MomentKind::TaskEvent(p) => {
            refs.task = store.task(&p.task_id).cloned();
            vec![&moment.origin]
        }
        MomentKind::NameChange(p) => vec![&p.participant_id],
        MomentKind::MlsService(_) => Vec::new(),
        MomentKind::IdentityChange(p) => vec![&p.participant_id],
        MomentKind::SecurityNotice(_) => Vec::new(),
        MomentKind::ContactRequest(p) => vec![&p.from],
        MomentKind::Handoff(p) => p.to_device.iter().chain([&p.from_device]).collect(),
        MomentKind::PrivacyReveal(p) => p.revealed.iter().map(|r| &r.by).collect(),
        MomentKind::Fallback(_) | MomentKind::System(_) => Vec::new(),
        MomentKind::Call(p) => {
            refs.call = store.call(&p.call_id).cloned();
            refs.call_changed = ramflux_desktop_core::call_peer(store, &moment.context_id)
                .and_then(|peer| store.participant(&peer))
                .filter(|p| p.identity.is_changed())
                .map(|p| p.id.clone());
            refs.call_back =
                matches!(
                    ramflux_desktop_core::check_start_call(store, &moment.context_id),
                    Ok(_) | Err(ramflux_desktop_core::IntentError::IdentityUnresolved(_))
                ) && store.unsupported_reason(ramflux_desktop_core::methods::CALL_INVITE).is_none();
            refs.call.as_ref().map(|c| vec![&c.peer]).unwrap_or_default()
        }
    };
    if let Some(origin) = store.participant(&moment.origin) {
        refs.people.insert(moment.origin.clone(), origin.clone());
    }
    for id in people {
        if let Some(p) = store.participant(id) {
            refs.people.insert(id.clone(), p.clone());
        }
    }
    refs.audit = audit
        .about(std::iter::once(moment.id.as_str()).chain(refs.grants.keys().map(|g| g.as_str())));
    for entry in &refs.audit {
        if let Actor::Agent(id) = &entry.proposed_by
            && let Some(p) = store.participant(id)
        {
            refs.people.insert(id.clone(), p.clone());
        }
    }
    refs
}

/// View-local state of one row, owned by the conversation field (rule R4).
#[derive(Clone)]
pub struct RowState {
    /// The row's disclosure is expanded.
    pub expanded: bool,
    /// Same sender immediately precedes this row within the grouping window.
    pub joined: bool,
    /// Same sender immediately follows this row within the grouping window.
    pub joined_next: bool,
    /// Retained message-menu trigger focus.
    pub menu_focus: Option<FocusHandle>,
    /// Retained native text selection, cleared with the current body's lifetime.
    pub message_text: Option<Entity<gpui_kit::component::input::TextareaState>>,
    /// The row is the target of "take me to what needs me".
    pub highlighted: bool,
    /// Text field drafts of a card, by node key.
    pub card_inputs: card::Inputs,
    /// Tabs, modal and list presentation a card keeps locally.
    pub card_local: card::Local,
    /// Compare state of a conflict.
    pub diff: Option<Entity<DiffState>>,
    /// Keyboard focus of the highlighted row ("take me to what needs me"
    /// moves focus here; Tab then reaches the row's own controls).
    pub focus: Option<FocusHandle>,
}

/// One rendered moment row.
#[derive(IntoElement)]
pub struct MomentView {
    row: MomentRow,
    sink: EventSink,
    state: RowState,
}

impl MomentView {
    /// A row emitting through `sink`, which must already be scoped to the moment.
    pub fn new(row: MomentRow, sink: EventSink, state: RowState) -> Self {
        Self { row, sink, state }
    }
}

impl RenderOnce for MomentView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { row, sink, state } = self;
        let moment = &row.moment;
        let lifecycle = moment.lifecycle;
        let body = match &moment.kind {
            MomentKind::Message(p) => {
                message::render(p, &row, &state, &sink, window, cx).into_any_element()
            }
            MomentKind::AgentSurface(p) => match row.card.clone() {
                Some(snap) => card::CardBody::new(
                    snap,
                    sink.scoped(Scope::Surface(p.surface_id.clone())),
                    state.card_inputs.clone(),
                    state.card_local.clone(),
                )
                .into_any_element(),
                None => div().into_any_element(),
            },
            MomentKind::ObjectTransfer(p) => {
                object_transfer::render(p, &row.refs, &sink, &state, cx).into_any_element()
            }
            MomentKind::Intervention(_) if row.refs.owner.is_some() => {
                intervention::task_reference(row.refs.owner.as_ref(), &sink, cx).into_any_element()
            }
            MomentKind::Intervention(p) => {
                intervention::InterventionBody::new(p.clone(), &row.refs, lifecycle, sink.clone())
                    .proposed_by(row.author.clone())
                    .expanded(state.expanded)
                    .into_any_element()
            }
            MomentKind::IdentityChange(p) => identity::render(p, &row.refs, cx).into_any_element(),
            MomentKind::SecurityNotice(p) => identity::notice(p, cx).into_any_element(),
            MomentKind::ContactRequest(p) => {
                contact::render(p, &row.refs, lifecycle, &sink, cx).into_any_element()
            }
            MomentKind::TaskProgress(_) => {
                task_progress::render(&row.refs, &sink, &state, cx).into_any_element()
            }
            MomentKind::Conflict(p) => {
                conflict::render(p, &row.refs, lifecycle, &sink, &state, cx).into_any_element()
            }
            MomentKind::PrivacyReveal(p) => {
                privacy::render(p, &row.refs, lifecycle, &sink, cx).into_any_element()
            }
            MomentKind::Handoff(p) => {
                handoff::render(p, &row.refs, lifecycle, &sink, cx).into_any_element()
            }
            MomentKind::System(p) => notice::system(p, &sink, cx).into_any_element(),
            MomentKind::Fallback(p) => notice::fallback(p, cx).into_any_element(),
            MomentKind::TaskEvent(p) => task_event::render(p, &row, cx).into_any_element(),
            MomentKind::Call(_) => call::render(&row.refs, moment.at, &sink, cx).into_any_element(),
            MomentKind::NameChange(p) => name_change::render(p, &row, cx).into_any_element(),
            MomentKind::MlsService(line) => {
                mls_group::render(line, &moment.context_id, &sink, cx).into_any_element()
            }
        };
        // A task event, a name change, a group rename and a membership record
        // from a signed group state are one compact line each: they carry
        // their own time.
        if matches!(moment.kind, MomentKind::Message(_)) {
            return message_bubble::render(&row, body, &sink, &state, window, cx)
                .into_any_element();
        }
        let compact = is_compact(&moment.kind);
        let focused = state.focus.as_ref().is_some_and(|f| f.is_focused(window));
        // A file transfer sits in the conversation like a message (design
        // 02 / H07): the sender's avatar beside the block, own files on the
        // right.
        if matches!(moment.kind, MomentKind::ObjectTransfer(_)) {
            let initial = ramflux_desktop_navigation::row::initial(&row.author);
            let is_agent_sender = row.refs.people.get(&moment.origin).is_some_and(|p| {
                p.kind == ramflux_desktop_core::ParticipantKind::Agent || p.ai_flag
            });
            return v_flex()
                .id(domain_id("moment", &moment.id))
                .role(Role::ListItem)
                .aria_label(accessible_label(&row))
                .aria_selected(state.highlighted)
                .test_support()
                .when_some(state.focus.as_ref(), |el, focus| el.track_focus(focus))
                .w_full()
                .min_w_0()
                .gap(space(1.))
                .when_some(row.day_header.clone(), |col, day| col.child(day_header(day, cx)))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap(space(2.))
                        .when(row.outbound, |line| line.justify_row_end())
                        .when(!row.outbound, |line| {
                            line.child(
                                div().id("transfer-avatar").test_support().flex_none().child(
                                    crate::message_shell::message_avatar(
                                        initial,
                                        is_agent_sender,
                                        cx,
                                    ),
                                ),
                            )
                        })
                        .child(
                            v_flex()
                                .min_w_0()
                                .max_w(gpui_kit::rems(448.0 / 15.0))
                                .w_full()
                                .gap(space(1.))
                                .rounded(cx.theme().radius)
                                .when(state.highlighted, |r| r.bg(cx.theme().muted))
                                .when(focused, |r| r.focus_ring_style(window, cx))
                                .child(header(&row, cx))
                                .child(body),
                        ),
                )
                .into_any_element();
        }
        if let MomentKind::AgentSurface(surface_payload) = &moment.kind {
            let palette = ramflux_desktop_navigation::palette(cx);
            let submitting = row.card.as_ref().and_then(|c| c.record.as_ref()).is_some_and(|r| {
                r.status == ramflux_desktop_core::CardStatus::PendingSubmit && !r.submit_failed
            });
            let card_actions = card_actions_bar(&row, surface_payload, &sink, cx);
            let reply_quote = surface_payload
                .reply_to
                .as_ref()
                .map(|target| surface_reply_quote(target, &row.refs, &sink, cx));
            let reactions = (!surface_payload.reactions.is_empty())
                .then(|| surface_reactions(&row, surface_payload, &sink, cx));
            let mls_status = mls_card_status_line(&row, cx);
            return v_flex()
                .id(domain_id("moment", &moment.id))
                .role(Role::ListItem)
                .aria_label(accessible_label(&row))
                .aria_selected(state.highlighted)
                .test_support()
                .when_some(state.focus.as_ref(), |el, focus| el.track_focus(focus))
                .w_full()
                .min_w_0()
                .gap(space(1.))
                .when_some(row.day_header.clone(), |col, day| col.child(day_header(day, cx)))
                .child(
                    v_flex()
                        .id("agent-card-surface")
                        .test_support()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .max_w(design_px(640.0))
                        .gap(space(3.))
                        .p(space(4.))
                        .rounded(design_px(palette.radius_card))
                        .bg(palette.surface_white)
                        .border_1()
                        .border_color(if state.highlighted {
                            cx.theme().ring
                        } else {
                            palette.line
                        })
                        .when(submitting, |r| r.opacity(0.6))
                        .when(focused, |r| r.focus_ring_style(window, cx))
                        .child(
                            h_flex()
                                .w_full()
                                .min_h(design_px(reaction_bar::TRIGGER_CIRCLE_PX + 4.0))
                                .items_center()
                                .justify_between()
                                .gap(space(2.))
                                .child(header(&row, cx))
                                .children(card_actions),
                        )
                        .children(reply_quote)
                        .child(body)
                        .children(reactions)
                        .children(mls_status)
                        .children(reaction_bar::anchor_bounds_canvas(moment.id.clone(), cx)),
                )
                .into_any_element();
        }
        let is_task_card = matches!(moment.kind, MomentKind::TaskProgress(_));
        v_flex()
            .id(domain_id("moment", &moment.id))
            .role(Role::ListItem)
            .aria_label(accessible_label(&row))
            .aria_selected(state.highlighted)
            .test_support()
            .when_some(state.focus.as_ref(), |el, focus| el.track_focus(focus))
            .w_full()
            .min_w_0()
            .gap(space(1.))
            .when_some(row.day_header.clone(), |col, day| col.child(day_header(day, cx)))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .when(is_task_card, |col| col.max_w(design_px(480.0)))
                    .gap(space(1.))
                    .px(space(2.))
                    .when(compact, |col| col.py(design_px(1.)))
                    .when(!compact, |col| col.py(space(1.)))
                    .rounded(cx.theme().radius)
                    .when(state.highlighted, |r| r.bg(cx.theme().muted))
                    .when(focused, |r| r.focus_ring_style(window, cx))
                    .when(!compact, |col| col.child(header(&row, cx)))
                    .child(body),
            )
            .into_any_element()
    }
}

/// Whether a row is one compact line with no header of its own.
/// The direction a message's body reads in: its own (the first strong
/// letter, skipping mentions, links and code), or the interface's when the
/// body has no letters or is not loaded.
fn body_direction(row: &MomentRow) -> ramflux_desktop_navigation::direction::LayoutDirection {
    row.body
        .as_deref()
        .and_then(crate::i18n::bidi::content_direction)
        .unwrap_or_else(ramflux_desktop_navigation::direction::layout_direction)
}

fn is_compact(kind: &MomentKind) -> bool {
    matches!(
        kind,
        MomentKind::TaskEvent(_)
            | MomentKind::NameChange(_)
            | MomentKind::MlsService(_)
            | MomentKind::IdentityChange(_)
            | MomentKind::SecurityNotice(_)
            | MomentKind::Call(_)
    )
}

/// Whether a row is a timeline event line (a service record, a name change,
/// a task event, a call record): consecutive events stack tightly, 4 px
/// apart, instead of the 12 px between conversation turns (X3 / D5).
pub(crate) fn is_timeline_event(kind: &MomentKind) -> bool {
    is_compact(kind)
}

/// What assistive technology announces for a row: its kind, author, time
/// and lifecycle state.
pub fn accessible_label(row: &MomentRow) -> SharedString {
    let moment = &row.moment;
    let base = i18n::tr_args(
        "moment.a11y.row",
        &[
            ("kind", &i18n::moment_kind(&moment.kind)),
            ("author", &ramflux_desktop_navigation::row::list_text(&row.author)),
            ("time", &i18n::time_of_day(moment.at)),
            ("state", &state_label(row).0),
        ],
    );
    // No spoken risk level (D-7), as there is no risk badge on screen.
    base
}

/// A day header: its rules share the row content's inset (`px_2`), so they
/// end where the cards below end.
/// The date separator's line.
const DAY_LINE_PX: f32 = 16.0;

fn day_header(day: SharedString, cx: &App) -> impl IntoElement {
    // Design `RF / Date separator`: a centred chip on the surface colour.
    let palette = ramflux_desktop_navigation::palette(cx);
    // 20 px high (12 px text on a 16 px line), 12 px above the first
    // bubble of the day (the row's 4 px gap and 8 px here).
    h_flex().w_full().justify_center().pt(space(2.)).pb(space(2.)).child(
        div()
            .px(space(2.))
            .py(space(0.5))
            .rounded(gpui_kit::rems(palette.radius_chip / 15.0))
            .bg(palette.surface)
            .design_text(style::meta().line(DAY_LINE_PX))
            .text_color(palette.secondary)
            .child(day),
    )
}

/// The state a row names, and whether its header shows it. A task row
/// names its task's state, in every state, with the words of its card; any
/// other row names its lifecycle, except a quiet `Done` (a delivered
/// message is not news).
fn state_label(row: &MomentRow) -> (SharedString, Option<StateTone>) {
    if let (MomentKind::TaskProgress(_), Some(task)) = (&row.moment.kind, &row.refs.task) {
        return (i18n::task_state(task.state), Some(StateTone::Task(task.state)));
    }
    let tone = match row.moment.lifecycle {
        Lifecycle::Done => None,
        lifecycle => Some(StateTone::Lifecycle(lifecycle)),
    };
    (i18n::lifecycle(row.moment.lifecycle), tone)
}

/// Which color a shown state takes.
#[derive(Clone, Copy)]
enum StateTone {
    Task(ramflux_desktop_core::TaskState),
    Lifecycle(Lifecycle),
}

impl StateTone {
    fn color(self, cx: &App) -> gpui_kit::Hsla {
        match self {
            Self::Task(state) => task_progress::state_color(state, cx),
            Self::Lifecycle(Lifecycle::NeedsMe) => cx.theme().warning,
            Self::Lifecycle(Lifecycle::Failed) => cx.theme().danger,
            Self::Lifecycle(Lifecycle::Done) => cx.theme().success,
            Self::Lifecycle(Lifecycle::Pending | Lifecycle::InProgress | Lifecycle::Dismissed) => {
                cx.theme().muted_foreground
            }
        }
    }
}

fn header(row: &MomentRow, cx: &App) -> impl IntoElement {
    let moment = &row.moment;
    // TaskProgress cards own their single crisp `#row-state` badge inside the
    // card header so status (e.g. `Done`) is never repeated in the outer row.
    let (label, tone) = state_label(row);
    let marker = (!matches!(moment.kind, MomentKind::TaskProgress(_)))
        .then_some(tone)
        .flatten()
        .map(|tone| (label, crate::tone::text(tone.color(cx), cx)));
    // An agent's card says so beside its name, as its messages do.
    let agent = row
        .refs
        .people
        .get(&moment.origin)
        .is_some_and(|p| p.kind == ramflux_desktop_core::ParticipantKind::Agent);
    let ai_member =
        !agent && is_mls(moment) && row.refs.people.get(&moment.origin).is_some_and(|p| p.ai_flag);
    let author = if agent {
        i18n::join(&row.author, &i18n::tr("message_ui.agent"))
    } else {
        row.author.clone()
    };
    h_flex()
        .gap(space(2.))
        .items_center()
        .text_size(text_caption())
        .child(
            div()
                .id("moment-sender")
                .test_support()
                .font_semibold()
                .text_color(cx.theme().foreground)
                .child(author),
        )
        .children(ai_member.then(|| crate::identity::ai_mark("moment-sender-ai", cx)))
        // A name that could pass for another's: a visible word, the full
        // id and an explanation, next to the name (never a mark on the
        // name itself).
        .when_some(row.author_warning.as_ref(), |header, (warning, mixed_only)| {
            header.child(crate::identity::author_warning(
                "author-name-warning",
                &moment.origin,
                warning,
                *mixed_only,
                cx,
            ))
        })
        .child(div().text_color(cx.theme().muted_foreground).child(i18n::time_of_day(moment.at)))
        .when_some(marker, |header, (label, color)| {
            header.child(div().id("row-state").text_color(color).child(label).test_support())
        })
}

fn populate_mls_post_refs(store: &Store, moment: &Moment, refs: &mut RowRefs) {
    if let Some(group) =
        moment.context_id.as_str().strip_prefix(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
    {
        refs.mls_is_admin = store.mls_is_admin(group);
        refs.mls_read_only = store.mls_read_only(group).is_some();
        if let Some(post) = crate::root::intent_map::mls_post_of(store, &moment.id) {
            refs.mls_post_id = Some(post.clone());
            refs.mls_deleting =
                store.mls_timeline(group).is_some_and(|tl| tl.deleting.contains(&post));
            refs.mls_delete_error = store.mls_delete_failure(&post).map(str::to_owned);
        }
    }
}

fn populate_mutation_gates(store: &Store, moment: &Moment, refs: &mut RowRefs) {
    let gated = |method: &str| {
        store.unsupported_reason(method).is_some()
            || store.context(&moment.context_id).is_some_and(|c| {
                store
                    .unsupported_reason(&ramflux_desktop_core::methods::in_context(method, c.kind))
                    .is_some()
            })
    };
    refs.reply_gated = gated(ramflux_desktop_core::methods::MESSAGE_REPLY);
    refs.edit_gated = gated(ramflux_desktop_core::methods::MESSAGE_EDIT);
    refs.react_gated = gated(ramflux_desktop_core::methods::MESSAGE_REACT);
    refs.delete_gated = gated(ramflux_desktop_core::methods::MESSAGE_DELETE);
}

fn resolve_reply_refs(
    store: &Store,
    moment: &Moment,
    reply_to: Option<&ramflux_desktop_core::ReplyRef>,
    refs: &mut RowRefs,
) {
    refs.reply_excerpt = reply_to.and_then(|reply| {
        let target =
            store.moment(&reply.message_id).filter(|m| m.context_id == moment.context_id)?;
        refs.reply_available = true;
        refs.reply_author = Some(store.participant(&target.origin).map_or_else(
            || ramflux_desktop_navigation::row::list_text(target.origin.short().as_str()),
            |p| {
                if p.display.is_empty() && is_mls(moment) {
                    crate::i18n::tr("group.member.unnamed")
                } else {
                    ramflux_desktop_navigation::row::list_text(&p.display)
                }
            },
        ));
        refs.reply_deleted = matches!(
            &target.kind,
            MomentKind::Message(p) if p.tombstone
        ) || matches!(
            &target.kind,
            MomentKind::MlsService(ramflux_desktop_core::mls_group::MlsServiceLine::Deleted)
        );
        if refs.reply_deleted {
            return None;
        }
        match &target.kind {
            MomentKind::AgentSurface(surface) => {
                let text = if !surface.fallback_text.trim().is_empty() {
                    surface.fallback_text.clone()
                } else {
                    store
                        .surface(&target.id)
                        .and_then(|s| s.fallback_text.clone())
                        .unwrap_or_else(|| i18n::tr("moment.kind.agent_surface").to_string())
                };
                Some(message_text::excerpt(&text))
            }
            MomentKind::Message(p) => match store.bodies().get(&reply.message_id) {
                Some(text) if !text.is_empty() => Some(message_text::excerpt(text)),
                _ if p.voice_note.is_some() => p.voice_note.as_ref().map(|vn| {
                    if vn.duration_ms > 0 {
                        i18n::tr_args(
                            "moment.voice_note.with_duration",
                            &[(
                                "duration",
                                &ramflux_desktop_core::format_voice_duration(vn.duration_ms),
                            )],
                        )
                        .to_string()
                    } else {
                        i18n::tr("moment.voice_note.label").to_string()
                    }
                }),
                Some(text) => Some(message_text::excerpt(text)),
                None => None,
            },
            _ => store.bodies().get(&reply.message_id).map(|text| message_text::excerpt(text)),
        }
    });
}

fn surface_reply_quote(
    target: &ramflux_desktop_core::ReplyRef,
    refs: &RowRefs,
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let label = if refs.reply_deleted {
        i18n::tr("message_ui.reply_deleted")
    } else {
        refs.reply_excerpt.as_deref().map_or_else(
            || {
                i18n::tr(if refs.reply_available {
                    "message_ui.reply_not_loaded"
                } else {
                    "moment.message.reply_missing"
                })
            },
            ramflux_desktop_navigation::row::list_text,
        )
    };
    let spoken = if refs.reply_excerpt.is_some() && !refs.reply_deleted {
        let text = label.trim_start_matches('\u{2068}').trim_end_matches('\u{2069}');
        i18n::tr_args("moment.message.reply", &[("text", text)])
    } else {
        label.clone()
    };
    let jump = sink.clone();
    let target_id = target.message_id.clone();
    let available = refs.reply_available;
    div()
        .id("surface-reply")
        .role(Role::Button)
        .aria_label(spoken)
        .test_support()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .when(available, |quote| {
            quote.cursor_pointer().on_click(move |_, window, cx| {
                jump.emit(
                    UiEventKind::FocusMomentRequested { moment_id: target_id.clone() },
                    window,
                    cx,
                )
            })
        })
        .child(reply_quote::reply_quote(
            refs.reply_author.clone().unwrap_or_else(|| i18n::tr("message_ui.quoted")),
            label,
            false,
            cx,
        ))
}

fn resolve_reaction_actors(
    store: &Store,
    moment: &Moment,
    reactions: &[ramflux_desktop_core::ReactionCount],
) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    if reactions.is_empty() {
        return out;
    }
    let you_label = || i18n::tr("reaction.you").to_string();
    let format_reactor = |display: &str, is_agent: bool| -> String {
        let clean = ramflux_desktop_navigation::row::list_text(display);
        if is_agent {
            i18n::join(&clean, &i18n::tr("message_ui.agent")).to_string()
        } else {
            clean.to_string()
        }
    };
    if let Some(group_id) = ramflux_desktop_core::mls_group::group_of(&moment.context_id) {
        let Some(post_id) = crate::root::intent_map::mls_post_of(store, &moment.id) else {
            return out;
        };
        let Some(tl) = store.mls_timeline(group_id) else {
            return out;
        };
        let Some(post) = tl.posted.values().find(|p| p.post_id == post_id) else {
            return out;
        };
        let members = store.mls_members(group_id);
        for r in &post.reactions {
            let mut names = Vec::new();
            let you = you_label();
            if r.mine {
                names.push(you.clone());
            }
            for anchor_id in &r.by {
                let anchor = anchor_id.expose();
                if let Some(member) = members.and_then(|m| m.rows.get(anchor)) {
                    if member.is_me {
                        if !names.contains(&you) {
                            names.push(you.clone());
                        }
                    } else {
                        let raw = member
                            .display
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| i18n::tr("group.member.unnamed").to_string());
                        let formatted = format_reactor(&raw, member.ai_flag);
                        if !names.contains(&formatted) {
                            names.push(formatted);
                        }
                    }
                    continue;
                }
                if let Some(author) = tl
                    .posted
                    .values()
                    .filter_map(|p| p.author.as_ref())
                    .find(|a| a.anchor == anchor)
                {
                    if author.is_me {
                        if !names.contains(&you) {
                            names.push(you.clone());
                        }
                    } else {
                        let raw = author
                            .display
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| i18n::tr("group.member.unnamed").to_string());
                        let formatted = format_reactor(&raw, author.ai_flag);
                        if !names.contains(&formatted) {
                            names.push(formatted);
                        }
                    }
                } else if let Some(agent_rec) = store.agents().find(|a| a.is_named(anchor)) {
                    let formatted = format_reactor(&agent_rec.persona.name, true);
                    if !names.contains(&formatted) {
                        names.push(formatted);
                    }
                }
            }
            if !names.is_empty() {
                out.insert(r.token.clone(), names);
            }
        }
        return out;
    }

    let me = selectors::self_participant(store);
    let peer = store
        .context(&moment.context_id)
        .filter(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
        .and_then(|c| c.participants.iter().find(|pid| Some(*pid) != me.as_ref()))
        .and_then(|pid| store.participant(pid));
    let you = you_label();
    for chip in reactions {
        let mut names = Vec::new();
        if chip.mine {
            names.push(you.clone());
        }
        if let Some(raw_actors) = store.reaction_actors(&moment.id, &chip.token) {
            for raw in raw_actors {
                let is_self = raw == "self"
                    || raw == "me"
                    || me.as_ref().is_some_and(|m| {
                        m.as_str() == raw
                            || m.as_str().strip_prefix("principal-") == Some(raw.as_str())
                    });
                if is_self {
                    if !names.contains(&you) {
                        names.push(you.clone());
                    }
                } else if let Some(p) = store
                    .participant(&ParticipantId::new(raw.clone()))
                    .or_else(|| store.participant(&ParticipantId::new(format!("principal-{raw}"))))
                {
                    let is_agent = p.kind == ramflux_desktop_core::ParticipantKind::Agent
                        || p.ai_flag
                        || store.agents().any(|a| a.is_named(raw) || a.is_named(p.id.as_str()));
                    let formatted = format_reactor(&p.display, is_agent);
                    if !names.contains(&formatted) {
                        names.push(formatted);
                    }
                } else if let Some(agent_rec) = store.agents().find(|a| a.is_named(raw)) {
                    let formatted = format_reactor(&agent_rec.persona.name, true);
                    if !names.contains(&formatted) {
                        names.push(formatted);
                    }
                } else {
                    let formatted = ramflux_desktop_navigation::row::list_text(raw).to_string();
                    if !formatted.is_empty() && !names.contains(&formatted) {
                        names.push(formatted);
                    }
                }
            }
        }
        if ((!chip.mine && chip.count >= 1) || (chip.mine && chip.count > 1))
            && names.len() < chip.count as usize
            && let Some(p) = peer
        {
            let is_agent = p.kind == ramflux_desktop_core::ParticipantKind::Agent
                || p.ai_flag
                || store.agents().any(|a| a.is_named(p.id.as_str()));
            let formatted = format_reactor(&p.display, is_agent);
            if !names.contains(&formatted) {
                names.push(formatted);
            }
        }
        if !names.is_empty() {
            out.insert(chip.token.clone(), names);
        }
    }
    out
}

fn surface_reactions(
    row: &MomentRow,
    payload: &ramflux_desktop_core::AgentSurfacePayload,
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let mls = is_mls(&row.moment);
    let mls_react_target = mls
        .then(|| {
            if !crate::root::intent_map::mls_posted(&row.moment.id)
                || row.refs.mls_deleting
                || row.refs.mls_read_only
            {
                return None;
            }
            let group_id =
                ramflux_desktop_core::mls_group::group_of(&row.moment.context_id)?.to_owned();
            let post_id = row.refs.mls_post_id.clone()?;
            Some((group_id, post_id))
        })
        .flatten();
    let dm_react_enabled = !mls && !row.refs.react_gated && Mutation::React.check().is_ok();
    let can_toggle = if mls { mls_react_target.is_some() } else { dm_react_enabled };
    let mine_reactions: Vec<String> =
        payload.reactions.iter().filter(|r| r.mine).map(|r| r.token.clone()).collect();
    let target = can_toggle.then(|| reaction_bar::ReactionTarget {
        moment_id: row.moment.id.clone(),
        sink: sink.clone(),
        mls: mls_react_target,
        mine_reactions,
        outbound: row.outbound,
    });
    reaction_bar::render_reaction_chips(
        reaction_bar::ReactionChipsSpec {
            container_id: "surface-reactions",
            chip_prefix: "surface-reaction",
            reactions: &payload.reactions,
            reactors: &row.refs.reaction_actors,
            can_toggle,
            outbound: false,
            target,
        },
        cx,
    )
}

fn card_actions_bar(
    row: &MomentRow,
    payload: &ramflux_desktop_core::AgentSurfacePayload,
    sink: &EventSink,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    if reaction_bar::is_quick_open_for(&row.moment.id, cx) {
        return None;
    }
    let mls = is_mls(&row.moment);
    let notepad = ramflux_desktop_core::is_notepad_id(&row.moment.context_id);
    let reply_enabled = !row.refs.reply_gated && Mutation::Reply.check().is_ok();
    let mine_reactions: Vec<String> =
        payload.reactions.iter().filter(|r| r.mine).map(|r| r.token.clone()).collect();
    if mls {
        let group_id =
            ramflux_desktop_core::mls_group::group_of(&row.moment.context_id)?.to_owned();
        let post_id = row.refs.mls_post_id.clone()?;
        let posted_any = crate::root::intent_map::mls_posted(&row.moment.id);
        let can_act = posted_any && !row.refs.mls_deleting && !row.refs.mls_read_only;
        let can_save = posted_any && !row.refs.mls_deleting && !notepad;
        let can_delete = row.outbound || row.refs.mls_is_admin;
        let react_target = reaction_bar::ReactionTarget {
            moment_id: row.moment.id.clone(),
            sink: sink.clone(),
            mls: Some((group_id.clone(), post_id.clone())),
            mine_reactions: mine_reactions.clone(),
            outbound: row.outbound,
        };
        let react_button = can_act.then(|| {
            reaction_bar::hover_react_trigger(
                domain_id("card-react-trigger", &row.moment.id),
                react_target.clone(),
                cx,
            )
        });
        let save_button = can_save.then(|| {
            let save_sink = sink.clone();
            reaction_bar::hover_circle_button(
                domain_id("card-save-trigger", &row.moment.id),
                i18n::tr("notepad.save_action"),
                crate::assets::notepad_svg(15.0, cx.theme().muted_foreground),
                cx,
            )
            .on_click(move |_, window, cx| {
                save_sink.emit(UiEventKind::SaveToNotepadPressed, window, cx);
            })
        });
        let menu_sink = sink.clone();
        let menu_target = react_target;
        let menu_button = Button::new(domain_id("mls-card-menu", &row.moment.id))
            .ghost()
            .small()
            .p_0()
            .size(design_px(reaction_bar::TRIGGER_CIRCLE_PX))
            .rounded_full()
            .accessibility_label(i18n::tr("message_ui.actions"))
            .child(Icon::new(IconName::Ellipsis).small().text_color(cx.theme().muted_foreground))
            .dropdown_menu(move |menu: PopupMenu, _, menu_cx| {
                let mut menu = if can_act {
                    reaction_bar::prepend_menu_reaction_row(menu, menu_target.clone(), menu_cx)
                } else {
                    menu
                };
                let reply_sink = menu_sink.clone();
                menu = menu.item(
                    PopupMenuItem::new(i18n::tr("message_ui.reply"))
                        .disabled(!reply_enabled || !can_act)
                        .on_click(move |_, window, cx| {
                            reply_sink.emit(UiEventKind::ReplyPressed, window, cx);
                        }),
                );
                if !notepad {
                    let save_sink = menu_sink.clone();
                    menu = menu.item(
                        PopupMenuItem::new(i18n::tr("notepad.save_action"))
                            .disabled(!can_save)
                            .on_click(move |_, window, cx| {
                                save_sink.emit(UiEventKind::SaveToNotepadPressed, window, cx);
                            }),
                    );
                }
                if can_delete {
                    let delete_sink = menu_sink.clone();
                    menu = menu.item(
                        PopupMenuItem::new(i18n::tr("group.delete.action"))
                            .disabled(!can_act)
                            .on_click(move |_, window, cx| {
                                delete_sink.emit(UiEventKind::DeleteForEveryonePressed, window, cx);
                            }),
                    );
                }
                menu
            });
        return Some(
            reaction_bar::hover_action_bar(cx)
                .children(react_button)
                .children(save_button)
                .child(menu_button)
                .into_any_element(),
        );
    }

    let can_react = !row.refs.react_gated && Mutation::React.check().is_ok();
    let can_delete_local = !row.refs.delete_gated && Mutation::DeleteLocal.check().is_ok();
    let can_delete_everyone = !row.refs.delete_gated && Mutation::DeleteEveryone.check().is_ok();
    let react_target = reaction_bar::ReactionTarget {
        moment_id: row.moment.id.clone(),
        sink: sink.clone(),
        mls: None,
        mine_reactions,
        outbound: row.outbound,
    };
    let react_button = can_react.then(|| {
        reaction_bar::hover_react_trigger(
            domain_id("card-react-trigger", &row.moment.id),
            react_target.clone(),
            cx,
        )
    });
    let save_button = (!notepad).then(|| {
        let save_sink = sink.clone();
        reaction_bar::hover_circle_button(
            domain_id("card-save-trigger", &row.moment.id),
            i18n::tr("notepad.save_action"),
            crate::assets::notepad_svg(15.0, cx.theme().muted_foreground),
            cx,
        )
        .on_click(move |_, window, cx| {
            save_sink.emit(UiEventKind::SaveToNotepadPressed, window, cx);
        })
    });
    let menu_sink = sink.clone();
    let menu_target = react_target;
    let menu_button = Button::new(domain_id("dm-card-menu", &row.moment.id))
        .ghost()
        .small()
        .p_0()
        .size(design_px(reaction_bar::TRIGGER_CIRCLE_PX))
        .rounded_full()
        .accessibility_label(i18n::tr("message_ui.actions"))
        .child(Icon::new(IconName::Ellipsis).small().text_color(cx.theme().muted_foreground))
        .dropdown_menu(move |menu: PopupMenu, _, menu_cx| {
            let mut menu = if can_react {
                reaction_bar::prepend_menu_reaction_row(menu, menu_target.clone(), menu_cx)
            } else {
                menu
            };
            let reply_sink = menu_sink.clone();
            menu = menu.item(
                PopupMenuItem::new(i18n::tr("message_ui.reply")).disabled(!reply_enabled).on_click(
                    move |_, window, cx| {
                        reply_sink.emit(UiEventKind::ReplyPressed, window, cx);
                    },
                ),
            );
            if !notepad {
                let save_sink = menu_sink.clone();
                menu = menu.item(PopupMenuItem::new(i18n::tr("notepad.save_action")).on_click(
                    move |_, window, cx| {
                        save_sink.emit(UiEventKind::SaveToNotepadPressed, window, cx);
                    },
                ));
            }
            let local_sink = menu_sink.clone();
            menu = menu.item(
                PopupMenuItem::new(i18n::tr("message_ui.delete_me"))
                    .disabled(!can_delete_local)
                    .on_click(move |_, window, cx| {
                        local_sink.emit(UiEventKind::DeleteForMePressed, window, cx);
                    }),
            );
            let everyone_sink = menu_sink.clone();
            menu.item(
                PopupMenuItem::new(i18n::tr("message_ui.delete_everyone"))
                    .disabled(!can_delete_everyone)
                    .on_click(move |_, window, cx| {
                        everyone_sink.emit(UiEventKind::DeleteForEveryonePressed, window, cx);
                    }),
            )
        });
    Some(
        reaction_bar::hover_action_bar(cx)
            .children(react_button)
            .children(save_button)
            .child(menu_button)
            .into_any_element(),
    )
}

fn mls_card_status_line(row: &MomentRow, cx: &App) -> Option<gpui_kit::AnyElement> {
    let (text, danger) = if row.refs.mls_deleting {
        (i18n::tr("group.delete.deleting"), false)
    } else if let Some(code) = &row.refs.mls_delete_error {
        (i18n::tr(ramflux_desktop_core::mls_group::error_key(code)), true)
    } else {
        return None;
    };
    let color =
        if danger { crate::tone::text(cx.theme().danger, cx) } else { cx.theme().muted_foreground };
    Some(
        div()
            .id("mls-card-status")
            .test_support()
            .role(Role::Status)
            .text_size(text_caption())
            .text_color(color)
            .child(text)
            .into_any_element(),
    )
}

#[cfg(test)]
mod sticker_verify_tests {
    use super::*;

    #[test]
    fn sticker_verification_cache_claims_once_and_caches_disk_sniff() {
        let dir = std::env::temp_dir().join(format!("rf-sticker-verify-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let good = dir.join("good.png");
        let bad = dir.join("bad.bin");
        std::fs::write(&good, b"\x89PNG\r\n\x1a\nrest-of-png").expect("write png");
        std::fs::write(&bad, b"NOT_AN_IMAGE_HEADER_BYTES").expect("write bad");

        let good_path = good.to_string_lossy().into_owned();
        let bad_path = bad.to_string_lossy().into_owned();
        let id_good = ObjectId::new("obj-sticker-good-test");
        let id_bad = ObjectId::new("obj-sticker-bad-test");

        assert_eq!(cached_sticker_verification(&id_good, &good_path), None);
        assert!(claim_sticker_verification(&id_good, &good_path));
        assert!(!claim_sticker_verification(&id_good, &good_path), "already in flight");
        assert!(verify_sticker_file_blocking(id_good.clone(), good_path.clone()));
        assert_eq!(cached_sticker_verification(&id_good, &good_path), Some(true));
        assert!(!claim_sticker_verification(&id_good, &good_path), "already cached");

        assert!(claim_sticker_verification(&id_bad, &bad_path));
        assert!(!verify_sticker_file_blocking(id_bad.clone(), bad_path.clone()));
        assert_eq!(cached_sticker_verification(&id_bad, &bad_path), Some(false));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
