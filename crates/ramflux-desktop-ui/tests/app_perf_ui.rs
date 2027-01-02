// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Positive and negative GPUI + FakeBus verification for desktop instant-open
//! performance optimizations:
//!
//! 1. Direct chat switching deduplicates `ReadIdentityState` and
//!    `ReadConversationSecurity` within the freshness window when cached state
//!    is present, while still dispatching on cold chats, explicit profile open,
//!    TTL expiry, and identity change invalidation.
//! 2. `MlsInfo` and `ProfileDock` render cached group/contact details on
//!    frame 0 without blocking on slow/held `group.info`, `group.requests.list`,
//!    or `group.avatar.get` RPCs; rapid reopens deduplicate within the freshness
//!    window; explicit `Refresh`, MLS mutations, and TTL expiry bypass or
//!    invalidate the throttle.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use parking_lot::{Condvar, Mutex};
use ramflux_desktop_core::mls_group as mls;
use ramflux_desktop_core::{ContextId, ParticipantId};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{DockTool, PrefsStore};
use serde_json::{Value, json};

const ACCOUNT: &str = "acct-main";
const DM_ANA: &str = "dm-ana";
const DM_BOB: &str = "dm-bob";
const PEER_ANA: &str = "principal-ana";
const PEER_BOB: &str = "principal-bob";
const MLS_GROUP: &str = "g-perf-info";

struct IsolatedDir(PathBuf);

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct GateLatch {
    closed: Mutex<bool>,
    changed: Condvar,
    timed_out: AtomicBool,
}

impl GateLatch {
    fn new() -> Self {
        Self {
            closed: Mutex::new(false),
            changed: Condvar::new(),
            timed_out: AtomicBool::new(false),
        }
    }

    fn close(&self) {
        *self.closed.lock() = true;
    }

    fn release(&self) {
        *self.closed.lock() = false;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut guard = self.closed.lock();
        while *guard {
            if self.changed.wait_for(&mut guard, Duration::from_secs(20)).timed_out() && *guard {
                self.timed_out.store(true, Ordering::SeqCst);
                panic!("test gate latch timed out");
            }
        }
    }
}

struct ReleaseOnDrop(Arc<GateLatch>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    mut cond: impl FnMut(&mut TestAppContext) -> bool,
) {
    let limit = Instant::now() + WAIT_LIMIT;
    while !cond(cx) {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 50);
    }
}

fn label_of(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    id: &'static str,
) -> Option<String> {
    in_window(cx, handle, move |window, _| {
        window.try_find(id).and_then(|el| el.label().map(str::to_owned))
    })
}

fn count_method(fake: &FakeBus, method: &str) -> usize {
    fake.seen().iter().filter(|r| r.method == method).count()
}

fn count_method_field(fake: &FakeBus, method: &str, field: &str, expected: &str) -> usize {
    fake.seen()
        .iter()
        .filter(|r| {
            r.method == method && r.body.get(field).and_then(Value::as_str) == Some(expected)
        })
        .count()
}

#[gpui_kit::test]
fn direct_chat_switch_deduplicates_identity_security_reads_and_respects_invalidation_and_ttl(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();

    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let ana_commit = ramflux_protocol::encode_base64url([0x11_u8; 32]);
    let bob_commit = ramflux_protocol::encode_base64url([0x22_u8; 32]);
    let ana_commit_bus = ana_commit.clone();
    let bob_commit_bus = bob_commit.clone();

    let path = socket_path("ui-perf-direct-identity");
    let scratch_dir = path.with_extension("scratch");
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
    let _cleanup = IsolatedDir(scratch_dir.clone());

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    row["networking"] = json!("live");
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames["account.status"].clone();
            st["state"] = json!("unlocked");
            st["networking"] = json!("live");
            Reply::Ok(st)
        }
        "identity.directory" => Reply::Ok(json!({
            "identities": [
                {
                    "principal_id": "principal-me",
                    "display_name": "Me",
                    "kind": "human",
                    "is_self": true
                },
                {
                    "principal_id": PEER_ANA,
                    "display_name": "Ana",
                    "kind": "human",
                    "contact_identity_commitment": ana_commit_bus
                },
                {
                    "principal_id": PEER_BOB,
                    "display_name": "Bob",
                    "kind": "human",
                    "contact_identity_commitment": bob_commit_bus
                }
            ],
            "next_cursor": null
        })),
        "contact.list" => Reply::Ok(json!({
            "contacts": [
                {
                    "link_id": "link-ana",
                    "requester_id": "principal-me",
                    "target_id": PEER_ANA,
                    "principal_id": PEER_ANA,
                    "display_name": "Ana",
                    "state": "accepted",
                    "reachable": true
                },
                {
                    "link_id": "link-bob",
                    "requester_id": "principal-me",
                    "target_id": PEER_BOB,
                    "principal_id": PEER_BOB,
                    "display_name": "Bob",
                    "state": "accepted",
                    "reachable": true
                }
            ]
        })),
        "group.list" => Reply::Ok(json!({ "groups": [], "cursor": null })),
        "conversation.directory" => Reply::Ok(json!({
            "conversations": [
                {
                    "id": DM_ANA,
                    "kind": "direct",
                    "title": "Ana",
                    "participants": ["principal-me", PEER_ANA],
                    "peer_principal_id": PEER_ANA
                },
                {
                    "id": DM_BOB,
                    "kind": "direct",
                    "title": "Bob",
                    "participants": ["principal-me", PEER_BOB],
                    "peer_principal_id": PEER_BOB
                }
            ],
            "next_cursor": null
        })),
        "message.read" => Reply::Ok(json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": body["conversation_id"],
            "messages": [],
            "next_before": null,
            "snapshot_sequence": 1
        })),
        "surface.list" => Reply::Ok(json!({ "surfaces": [], "next_cursor": null })),
        "task.list" => Reply::Ok(json!({ "tasks": [], "next_cursor": null })),
        "contact.verification.status" => Reply::Ok(json!({ "identity_state": "tofu" })),
        "conversation.security" => Reply::Ok(json!({
            "conversation_id": body["conversation_id"],
            "state": "ok",
            "epoch": 3,
            "members": [{ "anchor": "peer-anc", "device_id": "dev-1", "ai_flag": false }]
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or_else(|| json!({}))),
    });
    fake.enable_stream();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    cfg.settings_path = Some(scratch_dir.join("desktop-settings.json"));
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let (handle, shell) = open_with(cx, options);
    cx.update(|cx| i18n::select_locale("en", cx));
    wait_for_workspace(cx, &shell);
    wait_for(cx, "stream active and both direct conversations listed", |cx| {
        fake.streaming(ACCOUNT)
            && with_store(cx, &shell, |s| {
                s.context(&ContextId::new(DM_ANA)).is_some()
                    && s.context(&ContextId::new(DM_BOB)).is_some()
            })
    });

    // Cold selection of both chats: each dispatches identity + security reads.
    show_context(cx, handle, &shell, DM_ANA);
    wait_for(cx, "dm-ana security cached", |cx| {
        with_store(cx, &shell, |s| s.security(&ContextId::new(DM_ANA)).is_some())
    });
    show_context(cx, handle, &shell, DM_BOB);
    wait_for(cx, "dm-bob security cached", |cx| {
        with_store(cx, &shell, |s| s.security(&ContextId::new(DM_BOB)).is_some())
    });
    wait_for(cx, "both cold identity status reads observed on wire", |_| {
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &ana_commit,
        ) >= 1
            && count_method_field(
                &fake,
                "contact.verification.status",
                "contact_identity_commitment",
                &bob_commit,
            ) >= 1
    });

    let ana_id_base = count_method_field(
        &fake,
        "contact.verification.status",
        "contact_identity_commitment",
        &ana_commit,
    );
    let ana_sec_base =
        count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA);
    let bob_id_base = count_method_field(
        &fake,
        "contact.verification.status",
        "contact_identity_commitment",
        &bob_commit,
    );
    let bob_sec_base =
        count_method_field(&fake, "conversation.security", "conversation_id", DM_BOB);

    // Positive control: rapid switching A -> B -> A within the 30s TTL fires ZERO redundant reads.
    for target in [DM_ANA, DM_BOB, DM_ANA] {
        advance(cx, 1_000);
        show_context(cx, handle, &shell, target);
    }
    advance(cx, 300);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &ana_commit,
        ),
        ana_id_base,
        "switching back to warm dm-ana within TTL must not re-fire ReadIdentityState"
    );
    assert_eq!(
        count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA),
        ana_sec_base,
        "switching back to warm dm-ana within TTL must not re-fire ReadConversationSecurity"
    );
    assert_eq!(
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &bob_commit,
        ),
        bob_id_base,
        "switching back to warm dm-bob within TTL must not re-fire ReadIdentityState"
    );
    assert_eq!(
        count_method_field(&fake, "conversation.security", "conversation_id", DM_BOB),
        bob_sec_base,
        "switching back to warm dm-bob within TTL must not re-fire ReadConversationSecurity"
    );

    // Negative control 1: explicitly opening ProfileDock forces fresh reads AND renders cached peer immediately.
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.open_tool(DockTool::Contacts, window, cx));
    });
    assert!(exists(cx, handle, "dock-profile"), "ProfileDock renders immediately on frame 0");
    assert!(
        exists(cx, handle, "contacts-principal-ana"),
        "ProfileDock renders cached direct peer row immediately on frame 0"
    );
    wait_for(cx, "explicit ProfileDock open refreshes identity and security", |_| {
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &ana_commit,
        ) > ana_id_base
            && count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA)
                > ana_sec_base
    });
    let ana_id_after_profile = count_method_field(
        &fake,
        "contact.verification.status",
        "contact_identity_commitment",
        &ana_commit,
    );
    let ana_sec_after_profile =
        count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA);

    // Negative control 2: advancing GPUI clock past 30s TTL expires freshness for dm-bob.
    advance(cx, 31_000);
    show_context(cx, handle, &shell, DM_BOB);
    wait_for(cx, "TTL expiry triggers fresh identity and security reads for dm-bob", |_| {
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &bob_commit,
        ) > bob_id_base
            && count_method_field(&fake, "conversation.security", "conversation_id", DM_BOB)
                > bob_sec_base
    });

    // Refresh dm-ana once so it is warm again, then invalidate via `identity.changed` within TTL.
    show_context(cx, handle, &shell, DM_ANA);
    wait_for(cx, "dm-ana refreshed after TTL", |_| {
        count_method_field(
            &fake,
            "contact.verification.status",
            "contact_identity_commitment",
            &ana_commit,
        ) > ana_id_after_profile
            && count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA)
                > ana_sec_after_profile
    });
    show_context(cx, handle, &shell, DM_BOB);
    let ana_sec_before_change =
        count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA);
    let ana_gen_before =
        with_store(cx, &shell, |s| s.identity_change_gen(&ParticipantId::new(PEER_ANA)));

    // Negative control 3: `identity.changed` stream event invalidates freshness immediately.
    fake.publish(
        ACCOUNT,
        "contact.identity_changed",
        json!({
            "principal_id": PEER_ANA,
            "contact": ana_commit,
            "previous_anchor": "anchor-old",
            "new_anchor": "anchor-new",
            "ai_flag": false
        }),
    );
    wait_for(cx, "identity.changed increments identity_change_gen", |cx| {
        with_store(cx, &shell, |s| s.identity_change_gen(&ParticipantId::new(PEER_ANA)))
            > ana_gen_before
    });
    show_context(cx, handle, &shell, DM_ANA);
    wait_for(cx, "invalidation triggers fresh conversation.security on switch", |_| {
        count_method_field(&fake, "conversation.security", "conversation_id", DM_ANA)
            > ana_sec_before_change
    });

    fake.shutdown();
}

#[gpui_kit::test]
fn mls_info_renders_cached_frame_zero_deduplicates_reads_and_refresh_bypasses_throttle(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();

    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let path = socket_path("ui-perf-mls-info");
    let scratch_dir = path.with_extension("scratch");
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
    let _cleanup = IsolatedDir(scratch_dir.clone());

    let hold_rpc = Arc::new(GateLatch::new());
    let _release_guard = ReleaseOnDrop(Arc::clone(&hold_rpc));
    let hold_rpc_bus = Arc::clone(&hold_rpc);

    let group_description = Arc::new(Mutex::new("Cached description".to_owned()));
    let group_desc_bus = Arc::clone(&group_description);

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    row["networking"] = json!("live");
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames["account.status"].clone();
            st["state"] = json!("unlocked");
            st["networking"] = json!("live");
            Reply::Ok(st)
        }
        "group.list" => {
            let desc = group_desc_bus.lock().clone();
            Reply::Ok(json!({
                "groups": [{
                    "group_id": MLS_GROUP,
                    "name": "Perf Guild",
                    "description": desc,
                    "tier": 1000,
                    "members": 7,
                    "leaves": 0,
                    "agents": 1,
                    "approval": true,
                    "my_role": "owner",
                    "host_node": "node.example:8443",
                    "push": "all",
                    "catch_up": null,
                    "privacy_delay": null,
                    "quota": null,
                    "last_log_seq": 5,
                    "warnings": [],
                    "last_activity_at": 1_790_000_900_000_u64,
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 5,
                    "last_post": null,
                    "avatar": { "avatar_id": "av-slow-1", "updated_at": 1_790_000_900_000_u64 }
                }],
                "cursor": null
            }))
        }
        "group.info" => {
            hold_rpc_bus.wait();
            let desc = group_desc_bus.lock().clone();
            Reply::Ok(json!({
                "group_id": MLS_GROUP,
                "name": "Perf Guild",
                "description": desc,
                "tier": 1000,
                "members": 7,
                "leaves": 0,
                "agents": 1,
                "approval": true,
                "my_role": "owner",
                "host_node": "node.example:8443",
                "push": "all",
                "catch_up": null,
                "privacy_delay": null,
                "quota": null,
                "last_log_seq": 5,
                "warnings": [],
                "last_activity_at": 1_790_000_900_000_u64,
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 5,
                "last_post": null,
                "avatar": { "avatar_id": "av-slow-1", "updated_at": 1_790_000_900_000_u64 }
            }))
        }
        "group.requests.list" => {
            hold_rpc_bus.wait();
            Reply::Ok(json!({ "requests": [], "cursor": null }))
        }
        "group.avatar.get" => {
            hold_rpc_bus.wait();
            Reply::Ok(json!({ "avatar": null, "path": null }))
        }
        "group.history" => Reply::Ok(json!({
            "group_id": body["group_id"],
            "posts": [],
            "floor_log_seq": 1,
            "last_log_seq": 5,
            "more": false
        })),
        "group.refresh" => Reply::Ok(json!({ "groups": [] })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or_else(|| json!({}))),
    });
    fake.enable_stream();

    // Hold `group.info`, `group.requests.list`, and `group.avatar.get` BEFORE opening the group.
    hold_rpc.close();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    cfg.settings_path = Some(scratch_dir.join("desktop-settings.json"));
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let (handle, shell) = open_sized(cx, options, 1000.);
    cx.update(|cx| i18n::select_locale("en", cx));
    wait_for_workspace(cx, &shell);
    wait_for(cx, "MLS group cached from group.list while info/requests/avatar are held", |cx| {
        fake.streaming(ACCOUNT) && with_store(cx, &shell, |s| s.mls_group(MLS_GROUP).is_some())
    });

    // Open the MLS group conversation and immediately open Group Info while RPCs are HELD.
    let ws = workspace(cx, &shell);
    let mls_ctx = mls::context_id(MLS_GROUP);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_ctx.clone(), window, cx));
    });
    assert!(exists(cx, handle, "mls-header-info"), "MLS header renders immediately");
    click(cx, handle, "mls-header-info");

    // Frame 0 assertion: cached group name, member count, description render immediately
    // with zero loading blocker even though `group.info`, `group.requests.list`, and
    // `group.avatar.get` have not answered yet.
    assert!(exists(cx, handle, "mls-info-hero"), "MlsInfo hero must paint on frame 0");
    assert!(exists(cx, handle, "mls-info-name"), "MlsInfo name must paint on frame 0");
    assert_eq!(
        label_of(cx, handle, "mls-info-description").as_deref(),
        Some("Cached description"),
        "MlsInfo cached description must render on frame 0"
    );
    assert!(
        !exists(cx, handle, "mls-info-unknown"),
        "MlsInfo must never hide cached group details behind a loading state"
    );

    // ProfileDock also renders cached MLS group summary on frame 0.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.open_tool(DockTool::Contacts, window, cx));
    });
    assert!(
        exists(cx, handle, "dock-profile-mls-group"),
        "ProfileDock must render cached MLS group card on frame 0"
    );
    assert!(exists(cx, handle, "dock-profile-mls-members"));

    // Release the held RPCs and wait for initial fetches to settle.
    hold_rpc.release();
    wait_for(cx, "initial group.info and group.requests.list settled", |cx| {
        count_method(&fake, "group.info") >= 1
            && count_method(&fake, "group.requests.list") >= 1
            && with_store(cx, &shell, |s| s.mls_requests(MLS_GROUP).is_some_and(|p| p.loaded))
    });

    // Note counts right after initial settle:
    // - group open + Group Info open shared 1 `group.info`
    // - `Translator` + `mls_followups` + `MlsInfo::open` coalesced into 1 `group.avatar.get`
    let info_base = count_method(&fake, "group.info");
    let req_base = count_method(&fake, "group.requests.list");
    let avatar_base = count_method(&fake, "group.avatar.get");
    assert_eq!(
        info_base, 1,
        "opening chat then immediately opening Group Info must share one group.info fetch"
    );
    assert_eq!(
        avatar_base, 1,
        "startup listing + mls_followups + MlsInfo open must coalesce to one group.avatar.get"
    );

    // Positive control: close and reopen Group Info repeatedly within the 20s freshness window.
    for _ in 0..2 {
        click(cx, handle, "modal-close");
        advance(cx, 1_500);
        click(cx, handle, "mls-header-info");
        assert!(exists(cx, handle, "mls-info-hero"));
    }
    advance(cx, 250);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        count_method(&fake, "group.info"),
        info_base,
        "reopening MlsInfo within freshness window must not duplicate group.info"
    );
    assert_eq!(
        count_method(&fake, "group.requests.list"),
        req_base,
        "reopening MlsInfo within freshness window must not duplicate group.requests.list"
    );
    assert_eq!(
        count_method(&fake, "group.avatar.get"),
        avatar_base,
        "reopening MlsInfo within freshness window must not duplicate group.avatar.get"
    );

    // Negative control 1: explicit Refresh button MUST bypass throttle immediately.
    click(cx, handle, "mls-info-refresh");
    wait_for(cx, "explicit Refresh button dispatches fresh group.info", |_| {
        count_method(&fake, "group.info") == info_base + 1
    });
    let info_after_refresh = count_method(&fake, "group.info");

    // Negative control 2: MLS settings mutation invalidates freshness immediately.
    let gen_before = with_store(cx, &shell, |s| s.mls_mutation_gen(MLS_GROUP));
    *group_description.lock() = "Updated description".to_owned();
    fake.publish(
        ACCOUNT,
        "group.event",
        json!({
            "seq": 901,
            "group_id": MLS_GROUP,
            "log_seq": 6,
            "kind": "settings",
            "body": { "description": "Updated description" }
        }),
    );
    wait_for(cx, "MLS mutation event applied", |cx| {
        with_store(cx, &shell, |s| s.mls_mutation_gen(MLS_GROUP) > gen_before)
    });
    click(cx, handle, "modal-close");
    advance(cx, 500);
    click(cx, handle, "mls-header-info");
    wait_for(cx, "reopening MlsInfo after MLS mutation fetches fresh group.info", |_| {
        count_method(&fake, "group.info") > info_after_refresh
    });
    let info_after_mutation = count_method(&fake, "group.info");

    // Negative control 3: advancing GPUI clock past 20s TTL triggers a fresh read on reopen.
    click(cx, handle, "modal-close");
    advance(cx, 21_000);
    click(cx, handle, "mls-header-info");
    wait_for(cx, "TTL expiry triggers fresh group.info on reopen", |_| {
        count_method(&fake, "group.info") > info_after_mutation
    });

    fake.shutdown();
}
