// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial GPUI + FakeBus verification for MLS Group Avatar normalization,
//! `attachment.prepare.*` (`kind: "group"`) + `group.avatar.set` wire contract,
//! `AvatarCache` `avatar_id`-keyed live replacement cache busting, and E2EE
//! multiline Group `description` (`0..=512` Unicode chars).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use image::{ImageBuffer, Rgb};
use parking_lot::Mutex;
use ramflux_desktop_core::mls_group::{self as mls, SettingsField};
use ramflux_desktop_core::{Intent, IntentKind};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const ACCOUNT: &str = "acct-main";
const ADMIN_GROUP: &str = "g-admin-av";
const MEMBER_GROUP: &str = "g-member-ro";

struct IsolatedDir(PathBuf);

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct BusState {
    prepares: BTreeMap<String, PreparedUpload>,
    groups: BTreeMap<String, Value>,
    avatar_bytes: BTreeMap<String, Vec<u8>>,
    next_prepare: usize,
    next_avatar_rev: usize,
    next_log_seq: u64,
    created_groups: usize,
}

#[derive(Default)]
struct PreparedUpload {
    kind: String,
    group_id: String,
    mime: String,
    bytes: Vec<u8>,
    finished: bool,
    width: Option<u32>,
    height: Option<u32>,
    digest: String,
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

fn write_highres_nonsquare_jpeg(path: &Path) {
    // 800x600 landscape RGB image with deterministic gradient + checkerboard texture.
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(800, 600, |x, y| {
        let r = ((x * 255) / 800) as u8;
        let g = ((y * 255) / 600) as u8;
        let b = (((x / 16 + y / 16) % 2) * 180 + 40) as u8;
        Rgb([r, g, b])
    });
    img.save(path).expect("save 800x600 jpeg");
}

fn write_second_nonsquare_png(path: &Path) {
    // 600x900 portrait RGB PNG with completely distinct pixel colors.
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(600, 900, |x, y| {
        let r = (250_u32.saturating_sub((y * 200) / 900)) as u8;
        let g = (((x / 24) % 2) * 200 + 20) as u8;
        let b = ((x * 255) / 600) as u8;
        Rgb([r, g, b])
    });
    img.save(path).expect("save 600x900 png");
}

fn write_third_square_png(path: &Path) {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_fn(128, 128, |x, y| Rgb([30, (x * 2) as u8, (y * 2) as u8]));
    img.save(path).expect("save 128x128 png");
}

fn make_group_json(
    group_id: &str,
    name: &str,
    description: &str,
    role: &str,
    approval: bool,
) -> Value {
    json!({
        "group_id": group_id,
        "name": name,
        "description": description,
        "tier": 1000,
        "members": 3,
        "leaves": 0,
        "agents": 0,
        "approval": approval,
        "my_role": role,
        "host_node": "vd2-rf.sylvode.org:8443",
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
        "avatar": null
    })
}

#[gpui_kit::test]
fn mls_group_avatar_prepare_cache_bust_and_multiline_description_e2e(cx: &mut TestAppContext) {
    let _locale = locale_guard();

    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let path = socket_path("ui-mls-av-desc");
    let scratch_dir = path.with_extension("scratch");
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
    let _cleanup = IsolatedDir(scratch_dir.clone());

    let img_v1_jpg = scratch_dir.join("photo_v1_800x600.jpg");
    let img_v2_png = scratch_dir.join("photo_v2_600x900.png");
    let img_v3_png = scratch_dir.join("photo_v3_remote.png");
    let corrupt_img = scratch_dir.join("corrupt.png");
    write_highres_nonsquare_jpeg(&img_v1_jpg);
    write_second_nonsquare_png(&img_v2_png);
    write_third_square_png(&img_v3_png);
    std::fs::write(&corrupt_img, b"not-a-valid-image-payload").expect("write corrupt file");

    // Core's `group.avatar.get` writes to a single fixed path per `(owner, group_id)`!
    // Using a single fixed path here proves `AvatarCache` versions local filenames by
    // `avatar_id` so GPUI's `PathBuf`-keyed image cache busts immediately on replacement!
    let core_fixed_daemon_cache_dir = scratch_dir.join("daemon-core-cache");
    std::fs::create_dir_all(&core_fixed_daemon_cache_dir).expect("daemon cache dir");

    let bus_state = Arc::new(Mutex::new({
        let mut st = BusState { next_log_seq: 10, ..BusState::default() };
        st.groups.insert(
            ADMIN_GROUP.to_owned(),
            make_group_json(ADMIN_GROUP, "Design Guild", "", "owner", true),
        );
        st.groups.insert(
            MEMBER_GROUP.to_owned(),
            make_group_json(MEMBER_GROUP, "Announcements", "", "member", true),
        );
        st
    }));
    let bus_state_handler = Arc::clone(&bus_state);
    let daemon_cache_for_bus = core_fixed_daemon_cache_dir.clone();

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
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.prepare.begin" => {
            let mut st = bus_state_handler.lock();
            st.next_prepare += 1;
            let prep_id = format!("prep-av-{}", st.next_prepare);
            st.prepares.insert(
                prep_id.clone(),
                PreparedUpload {
                    kind: body["kind"].as_str().unwrap_or_default().to_owned(),
                    group_id: body["group_id"].as_str().unwrap_or_default().to_owned(),
                    mime: body["mime"].as_str().unwrap_or_default().to_owned(),
                    ..PreparedUpload::default()
                },
            );
            Reply::Ok(json!({
                "prepare_id": prep_id,
                "generation": 1,
                "state": "accepting",
                "accepted_through": 0,
                "max_chunk": 16_384
            }))
        }
        "attachment.prepare.chunk" => {
            let prep_id = body["prepare_id"].as_str().unwrap_or_default();
            let offset = body["offset"].as_u64().unwrap_or(0) as usize;
            let chunk = ramflux_protocol::decode_base64url(
                body["data_base64"].as_str().unwrap_or_default(),
            )
            .expect("valid base64url chunk");
            let mut st = bus_state_handler.lock();
            let Some(prep) = st.prepares.get_mut(prep_id) else {
                return Reply::Error("ValidationFailed", "unknown prepare".to_owned());
            };
            assert_eq!(offset, prep.bytes.len(), "contiguous chunk offset");
            prep.bytes.extend_from_slice(&chunk);
            Reply::Ok(json!({
                "prepare_id": prep_id,
                "generation": 1,
                "state": "accepting",
                "accepted_through": prep.bytes.len()
            }))
        }
        "attachment.prepare.finish" => {
            let prep_id = body["prepare_id"].as_str().unwrap_or_default();
            let len = body["plaintext_length"].as_u64().unwrap_or(0) as usize;
            let mut st = bus_state_handler.lock();
            let Some(prep) = st.prepares.get_mut(prep_id) else {
                return Reply::Error("ValidationFailed", "unknown prepare".to_owned());
            };
            assert_eq!(len, prep.bytes.len(), "plaintext_length matches streamed bytes");
            prep.finished = true;
            prep.width = body["width"].as_u64().and_then(|n| u32::try_from(n).ok());
            prep.height = body["height"].as_u64().and_then(|n| u32::try_from(n).ok());
            prep.digest = body["plaintext_digest"].as_str().unwrap_or_default().to_owned();
            Reply::Ok(json!({
                "prepare_id": prep_id,
                "generation": 1,
                "state": "accepted",
                "accepted_through": len
            }))
        }
        "attachment.prepare.cancel" => Reply::Ok(json!({ "state": "cleaning" })),
        "group.list" => {
            let st = bus_state_handler.lock();
            let rows: Vec<Value> = st.groups.values().cloned().collect();
            Reply::Ok(json!({ "groups": rows, "cursor": null }))
        }
        "group.info" => {
            let gid = body["group_id"].as_str().unwrap_or_default();
            let st = bus_state_handler.lock();
            match st.groups.get(gid) {
                Some(row) => Reply::Ok(row.clone()),
                None => Reply::Error("not_member", "unknown group".to_owned()),
            }
        }
        "group.history" => Reply::Ok(json!({
            "group_id": body["group_id"],
            "posts": [],
            "floor_log_seq": 1,
            "last_log_seq": 5,
            "more": false
        })),
        "group.members" => Reply::Ok(json!({
            "rows": [{
                "anchor": "anc-me",
                "display": "Me",
                "role": "owner",
                "ai_flag": false,
                "devices": ["dev-1"],
                "is_me": true
            }],
            "cursor": null
        })),
        "group.requests.list" => Reply::Ok(json!({ "requests": [], "cursor": null })),
        "group.refresh" => Reply::Ok(json!({ "groups": [] })),
        "group.avatar.set" => {
            // Strict Core contract: MUST pass `"image": "<prepare_id>"` and NEVER `"path"`!
            if body.get("path").is_some() {
                return Reply::Error("InvalidArgument", "unexpected `path` field".to_owned());
            }
            let gid = body["group_id"].as_str().unwrap_or_default().to_owned();
            let prep_id = body["image"].as_str().unwrap_or_default().to_owned();
            let mut st = bus_state_handler.lock();
            let Some(prep) = st.prepares.get(&prep_id) else {
                return Reply::Error("not_owner", "missing accepted prepare".to_owned());
            };
            assert!(prep.finished, "prepare must be finished before group.avatar.set");
            assert_eq!(prep.kind, "group");
            assert_eq!(prep.group_id, gid);
            assert_eq!(prep.mime, "image/png");
            let png = prep.bytes.clone();
            assert!(png.len() <= 40_960, "avatar PNG {} > 40960 B", png.len());
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
            let decoded = image::load_from_memory(&png).expect("decode prepared PNG");
            assert_eq!(decoded.width(), decoded.height(), "prepared PNG must be 1:1 square");
            assert!((64..=512).contains(&decoded.width()));

            st.next_avatar_rev += 1;
            st.next_log_seq += 1;
            let rev = st.next_avatar_rev;
            let log_seq = st.next_log_seq;
            let avatar_id = format!("av-rev-{rev}");
            let avatar_meta = json!({
                "avatar_id": avatar_id,
                "updated_at": 1_790_001_000_000_u64 + (rev as u64) * 1000
            });
            st.avatar_bytes.insert(gid.clone(), png);
            if let Some(group_row) = st.groups.get_mut(&gid) {
                group_row["avatar"] = avatar_meta.clone();
                group_row["last_log_seq"] = json!(log_seq);
            }
            Reply::Ok(json!({
                "state": "applied",
                "log_seq": log_seq,
                "avatar": avatar_meta
            }))
        }
        "group.avatar.get" => {
            let gid = body["group_id"].as_str().unwrap_or_default();
            let st = bus_state_handler.lock();
            let avatar_meta =
                st.groups.get(gid).and_then(|g| g.get("avatar")).cloned().unwrap_or(Value::Null);
            if avatar_meta.is_null() {
                return Reply::Ok(json!({ "avatar": null, "path": null }));
            }
            let Some(bytes) = st.avatar_bytes.get(gid) else {
                return Reply::Ok(json!({ "avatar": null, "path": null }));
            };
            // Deliberately overwrite the EXACT SAME fixed file path per group_id,
            // mirroring Core's `settings::cache_file(root, owner, id)`.
            let fixed_path = daemon_cache_for_bus.join(format!("{gid}.png"));
            std::fs::write(&fixed_path, bytes).expect("write fixed daemon avatar file");
            Reply::Ok(json!({
                "avatar": avatar_meta,
                "path": fixed_path.to_string_lossy()
            }))
        }
        "group.avatar.clear" => {
            let gid = body["group_id"].as_str().unwrap_or_default();
            let mut st = bus_state_handler.lock();
            st.next_log_seq += 1;
            let log_seq = st.next_log_seq;
            st.avatar_bytes.remove(gid);
            if let Some(group_row) = st.groups.get_mut(gid) {
                group_row["avatar"] = Value::Null;
                group_row["last_log_seq"] = json!(log_seq);
            }
            Reply::Ok(json!({ "state": "applied", "log_seq": log_seq, "avatar": null }))
        }
        "group.create" => {
            let mut st = bus_state_handler.lock();
            st.created_groups += 1;
            let gid = format!("g-created-{}", st.created_groups);
            let name = body["name"].as_str().unwrap_or_default();
            let description = body["description"].as_str().unwrap_or_default();
            let approval = body["approval"].as_bool().unwrap_or(true);
            st.groups
                .insert(gid.clone(), make_group_json(&gid, name, description, "owner", approval));
            Reply::Ok(json!({
                "group_id": gid,
                "invite": {
                    "invite_id": "inv-1",
                    "link": "ramflux://group/join?l=testinvite1234567890",
                    "max_uses": 100,
                    "uses_left": 100,
                    "expires_at": 1_890_000_000_000_u64,
                    "revoked": false
                }
            }))
        }
        "group.invite.list" => Reply::Ok(json!({ "invites": [] })),
        "group.settings.set" => {
            // Strict Core one-field-per-call check: group_id + exactly ONE of name/description/approval/push!
            let obj = body.as_object().expect("settings object");
            let mut fields = obj.keys().filter(|k| k.as_str() != "group_id").collect::<Vec<_>>();
            fields.sort();
            if fields.len() != 1 {
                return Reply::Error(
                    "InvalidArgument",
                    format!("expected exactly 1 setting field, got {fields:?}"),
                );
            }
            let gid = body["group_id"].as_str().unwrap_or_default().to_owned();
            let mut st = bus_state_handler.lock();
            st.next_log_seq += 1;
            let log_seq = st.next_log_seq;
            if let Some(group_row) = st.groups.get_mut(&gid) {
                if let Some(name) = body.get("name").and_then(Value::as_str) {
                    group_row["name"] = json!(name);
                }
                if let Some(desc) = body.get("description").and_then(Value::as_str) {
                    group_row["description"] = json!(desc);
                }
                if let Some(app) = body.get("approval").and_then(Value::as_bool) {
                    group_row["approval"] = json!(app);
                }
                group_row["last_log_seq"] = json!(log_seq);
            }
            Reply::Ok(json!({ "state": "applied", "log_seq": log_seq }))
        }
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
    let (handle, shell) = open_sized(cx, options, 1180.);
    cx.update(|cx| i18n::select_locale("en", cx));
    wait_for_workspace(cx, &shell);
    wait_for(cx, "stream active and MLS groups listed", |cx| {
        fake.streaming(ACCOUNT)
            && with_store(cx, &shell, |s| {
                s.mls_group(ADMIN_GROUP).is_some() && s.mls_group(MEMBER_GROUP).is_some()
            })
    });

    // =========================================================================
    // PART 1: Open `ADMIN_GROUP`, verify initial Group Info controls & empty description affordance
    // =========================================================================
    let ws = workspace(cx, &shell);
    let admin_ctx = mls::context_id(ADMIN_GROUP);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(admin_ctx.clone(), window, cx));
    });
    wait_for(cx, "MLS group header rendered", |cx| exists(cx, handle, "mls-header-info"));
    click(cx, handle, "mls-header-info");
    wait_for(cx, "Group Info hero rendered", |cx| exists(cx, handle, "mls-info-hero"));

    assert!(exists(cx, handle, "mls-info-avatar"));
    assert!(exists(cx, handle, "mls-info-avatar-change"));
    assert!(!exists(cx, handle, "mls-info-avatar-clear"), "no clear button before avatar set");
    assert_eq!(
        label_of(cx, handle, "mls-info-avatar-change").as_deref(),
        Some(tr("group.avatar.change").as_ref())
    );
    assert!(
        exists(cx, handle, "mls-info-add-description"),
        "owner/admin sees tappable Add group description when description is empty"
    );
    assert!(!exists(cx, handle, "mls-info-description"));

    // =========================================================================
    // PART 2: Initial high-res non-square 800x600 JPEG avatar set -> prepare + cache
    // =========================================================================
    let store_entity = store_handle(cx, &shell);
    let v1_path_str = img_v1_jpg.to_string_lossy().into_owned();
    cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::MlsAvatarSet {
                    group_id: ADMIN_GROUP.to_owned(),
                    path: v1_path_str,
                }),
                cx,
            );
        });
    });

    wait_for(cx, "v1 group avatar set and cached via group.avatar.get", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_avatar_id(ADMIN_GROUP) == Some("av-rev-1")
                && s.mls_avatar_path(ADMIN_GROUP).is_some()
        })
    });

    let fixed_daemon_file = core_fixed_daemon_cache_dir
        .join(format!("{ADMIN_GROUP}.png"))
        .to_string_lossy()
        .into_owned();
    let cached_v1 = with_store(cx, &shell, |s| {
        s.mls_avatar_path(ADMIN_GROUP).expect("v1 cached path").to_owned()
    });
    assert_ne!(
        cached_v1, fixed_daemon_file,
        "AvatarCache must store under an avatar_id-keyed path, never the fixed daemon path"
    );
    assert!(Path::new(&cached_v1).exists(), "v1 cached PNG exists on disk");
    let v1_bytes = std::fs::read(&cached_v1).expect("read v1 cached PNG");

    // Verify wire calls: `attachment.prepare.{begin,chunk,finish}` -> `group.avatar.set` (`image`, never `path`) -> `group.avatar.get`.
    let seen_v1 = fake.seen();
    assert!(
        seen_v1.iter().any(|r| r.method == "attachment.prepare.begin"
            && r.body["kind"] == "group"
            && r.body["group_id"] == ADMIN_GROUP
            && r.body["mime"] == "image/png"),
        "attachment.prepare.begin must stage kind=group image/png"
    );
    assert!(seen_v1.iter().any(|r| r.method == "attachment.prepare.chunk"));
    assert!(seen_v1.iter().any(|r| r.method == "attachment.prepare.finish"));
    let set_calls_v1: Vec<_> = seen_v1.iter().filter(|r| r.method == "group.avatar.set").collect();
    assert_eq!(set_calls_v1.len(), 1);
    assert!(set_calls_v1[0].body.get("path").is_none(), "NEVER send `path` to group.avatar.set");
    assert_eq!(set_calls_v1[0].body["image"], "prep-av-1");

    // UI button updates to "Replace photo" and "Remove photo" appears!
    advance(cx, 100);
    assert_eq!(
        label_of(cx, handle, "mls-info-avatar-change").as_deref(),
        Some(tr("group.avatar.replace").as_ref()),
        "once an avatar is set, button label updates to Replace photo"
    );
    assert!(exists(cx, handle, "mls-info-avatar-clear"), "Remove photo button appears once set");

    // Check zh-CN locale label for Replace photo.
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    advance(cx, 100);
    assert_eq!(
        label_of(cx, handle, "mls-info-avatar-change").as_deref(),
        Some("\u{66f4}\u{6362}\u{7fa4}\u{5934}\u{50cf}")
    );
    cx.update(|cx| i18n::select_locale("en", cx));
    advance(cx, 100);

    // =========================================================================
    // PART 3: Replace existing group avatar with 600x900 PNG -> new avatar_id busts path cache & evicts v1!
    // =========================================================================
    let v2_path_str = img_v2_png.to_string_lossy().into_owned();
    cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::MlsAvatarSet {
                    group_id: ADMIN_GROUP.to_owned(),
                    path: v2_path_str,
                }),
                cx,
            );
        });
    });

    wait_for(cx, "v2 replacement avatar set and cached under distinct path", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_avatar_id(ADMIN_GROUP) == Some("av-rev-2")
                && s.mls_avatar_path(ADMIN_GROUP).is_some_and(|p| p != cached_v1)
        })
    });

    let cached_v2 = with_store(cx, &shell, |s| {
        s.mls_avatar_path(ADMIN_GROUP).expect("v2 cached path").to_owned()
    });
    assert_ne!(cached_v2, cached_v1, "replaced avatar MUST get a distinct PathBuf for GPUI");
    assert!(Path::new(&cached_v2).exists(), "v2 cached PNG exists on disk");
    assert!(!Path::new(&cached_v1).exists(), "older v1 cached PNG must be evicted from disk");
    let v2_bytes = std::fs::read(&cached_v2).expect("read v2 cached PNG");
    assert_ne!(v1_bytes, v2_bytes, "v2 cached PNG bytes must match the new image, not v1");

    // Live remote replacement via `group.event` (`kind: "settings"`) from another admin!
    {
        let remote_png =
            ramflux_desktop_sdk::importer::avatar::encode_square_avatar_png(&img_v3_png)
                .expect("encode v3");
        let mut st = bus_state.lock();
        st.avatar_bytes.insert(ADMIN_GROUP.to_owned(), remote_png);
        if let Some(group_row) = st.groups.get_mut(ADMIN_GROUP) {
            group_row["avatar"] =
                json!({ "avatar_id": "av-rev-3-remote", "updated_at": 1_790_002_000_000_u64 });
        }
    }
    fake.publish(
        ACCOUNT,
        "group.event",
        json!({
            "seq": 501,
            "group_id": ADMIN_GROUP,
            "log_seq": 30,
            "kind": "settings",
            "body": {
                "avatar": { "avatar_id": "av-rev-3-remote", "updated_at": 1_790_002_000_000_u64 }
            }
        }),
    );

    wait_for(cx, "remote settings avatar replacement re-fetched and cache-busted", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_avatar_id(ADMIN_GROUP) == Some("av-rev-3-remote")
                && s.mls_avatar_path(ADMIN_GROUP).is_some_and(|p| p != cached_v2)
        })
    });
    let cached_v3 = with_store(cx, &shell, |s| {
        s.mls_avatar_path(ADMIN_GROUP).expect("v3 cached path").to_owned()
    });
    assert!(Path::new(&cached_v3).exists());
    assert!(!Path::new(&cached_v2).exists(), "v2 evicted when v3 arrives");

    // Negative Control: Corrupt image file fails closed without mutating or losing `cached_v3`!
    let set_count_before_corrupt =
        fake.seen().iter().filter(|r| r.method == "group.avatar.set").count();
    let corrupt_path_str = corrupt_img.to_string_lossy().into_owned();
    cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::MlsAvatarSet {
                    group_id: ADMIN_GROUP.to_owned(),
                    path: corrupt_path_str,
                }),
                cx,
            );
        });
    });
    wait_for(cx, "corrupt avatar fails closed with avatar_invalid_image", |cx| {
        with_store(cx, &shell, |s| s.mls_avatar_error(ADMIN_GROUP) == Some("avatar_invalid_image"))
    });
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "group.avatar.set").count(),
        set_count_before_corrupt,
        "corrupt image must fail closed before calling group.avatar.set"
    );
    assert_eq!(
        with_store(cx, &shell, |s| s.mls_avatar_path(ADMIN_GROUP).map(str::to_owned)),
        Some(cached_v3.clone()),
        "failed avatar replacement preserves prior valid cached avatar atomically"
    );

    // Clear avatar via `#mls-info-avatar-clear`.
    click(cx, handle, "mls-info-avatar-clear");
    wait_for(cx, "group.avatar.clear settles and evicts local cache", |cx| {
        with_store(cx, &shell, |s| s.mls_avatar_path(ADMIN_GROUP).is_none())
    });
    assert!(!Path::new(&cached_v3).exists(), "cleared avatar file evicted from disk");

    // =========================================================================
    // PART 4: Tappable `#mls-info-add-description` -> Group Settings (`#mls-settings-description`)
    //         Edit multiline description, negative >512 control, and clear to `""`!
    // =========================================================================
    assert!(exists(cx, handle, "mls-info-add-description"));
    click(cx, handle, "mls-info-add-description");
    wait_for(cx, "Group Settings opens from Add group description", |cx| {
        exists(cx, handle, "mls-settings-description")
            && exists(cx, handle, "mls-settings-save-description")
            && exists(cx, handle, "mls-settings-description-count")
    });
    assert_eq!(label_of(cx, handle, "mls-settings-description-count").as_deref(), Some("0 / 512"));

    // Negative Control: > 512 chars rejected by policy & UI!
    let over_512 = "x".repeat(513);
    type_into(cx, handle, "mls-settings-description", &over_512);
    advance(cx, 100);
    assert_eq!(
        label_of(cx, handle, "mls-settings-description-count").as_deref(),
        Some("513 / 512")
    );
    let settings_calls_before =
        fake.seen().iter().filter(|r| r.method == "group.settings.set").count();
    click(cx, handle, "mls-settings-save-description");
    advance(cx, 150);
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "group.settings.set").count(),
        settings_calls_before,
        "> 512 chars description MUST be blocked from sending group.settings.set"
    );

    // Also verify policy rejects > 512 chars and NUL control char directly!
    let bad_policy_res = with_store(cx, &shell, |s| {
        ramflux_desktop_core::handle_intent(
            s,
            Intent::human(IntentKind::MlsSettingsSet {
                group_id: ADMIN_GROUP.to_owned(),
                field: SettingsField::Description("bad\0nul".to_owned()),
            }),
            ramflux_desktop_core::Timestamp(1_000),
        )
    });
    assert!(bad_policy_res.is_err(), "NUL control byte in description must fail closed");

    // Re-open settings cleanly, type multiline description, and click `#mls-settings-save-description`!
    click(cx, handle, "mls-settings-cancel");
    wait_for(cx, "returned to Group Info", |cx| exists(cx, handle, "mls-info-add-description"));
    click(cx, handle, "mls-info-add-description");
    wait_for(cx, "Group Settings reopened", |cx| exists(cx, handle, "mls-settings-description"));

    let multiline_desc = "Core architecture & specs\n\u{7b2c}\u{4e8c}\u{884c}\u{ff1a}\u{7aef}\u{5230}\u{7aef}\u{52a0}\u{5bc6}\u{7fa4}\u{63cf}\u{8ff0}";
    type_into(cx, handle, "mls-settings-description", multiline_desc);
    advance(cx, 100);
    let expected_count = format!("{} / 512", multiline_desc.chars().count());
    assert_eq!(
        label_of(cx, handle, "mls-settings-description-count").as_deref(),
        Some(expected_count.as_str())
    );
    click(cx, handle, "mls-settings-save-description");

    wait_for(cx, "group.settings.set sent with one-field description", |_| {
        fake.seen().iter().any(|r| {
            r.method == "group.settings.set"
                && r.body["group_id"] == ADMIN_GROUP
                && r.body["description"] == multiline_desc
                && r.body.get("name").is_none()
                && r.body.get("approval").is_none()
        })
    });

    // Publish committed settings event and verify `#mls-info-description` renders multiline description!
    let committed_seq = bus_state.lock().groups[ADMIN_GROUP]["last_log_seq"].as_u64().unwrap_or(20);
    fake.publish(
        ACCOUNT,
        "group.event",
        json!({
            "seq": 502,
            "group_id": ADMIN_GROUP,
            "log_seq": committed_seq,
            "kind": "settings",
            "body": {
                "description": multiline_desc
            }
        }),
    );

    wait_for(cx, "store updated with multiline description", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group(ADMIN_GROUP).map(|g| g.description.as_str()) == Some(multiline_desc)
        })
    });

    click(cx, handle, "mls-settings-cancel");
    wait_for(cx, "Group Info renders #mls-info-description", |cx| {
        exists(cx, handle, "mls-info-description")
    });
    assert_eq!(label_of(cx, handle, "mls-info-description").as_deref(), Some(multiline_desc));
    assert!(
        !exists(cx, handle, "mls-info-add-description"),
        "Add group description hides when description is present"
    );

    // Now clear description back to `""` via Group Settings!
    click(cx, handle, "mls-info-settings");
    wait_for(cx, "Group Settings opened with existing description", |cx| {
        exists(cx, handle, "mls-settings-description")
    });
    cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::MlsSettingsSet {
                    group_id: ADMIN_GROUP.to_owned(),
                    field: SettingsField::Description(String::new()),
                }),
                cx,
            );
        });
    });
    wait_for(cx, "group.settings.set clears description to empty string", |_| {
        fake.seen().iter().any(|r| {
            r.method == "group.settings.set"
                && r.body["group_id"] == ADMIN_GROUP
                && r.body["description"] == ""
        })
    });
    let clear_seq = bus_state.lock().groups[ADMIN_GROUP]["last_log_seq"].as_u64().unwrap_or(21);
    fake.publish(
        ACCOUNT,
        "group.event",
        json!({
            "seq": 503,
            "group_id": ADMIN_GROUP,
            "log_seq": clear_seq,
            "kind": "settings",
            "body": { "description": "" }
        }),
    );
    wait_for(cx, "description cleared in store", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group(ADMIN_GROUP).is_some_and(|g| g.description.is_empty())
        })
    });
    click(cx, handle, "mls-settings-cancel");
    wait_for(cx, "Add group description reappears once cleared", |cx| {
        exists(cx, handle, "mls-info-add-description")
            && !exists(cx, handle, "mls-info-description")
    });

    // =========================================================================
    // PART 5: Create Group with multiline `#mls-create-description` + >512 negative control
    // =========================================================================
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
    });
    wait_for(cx, "Groups section create button visible", |cx| {
        exists(cx, handle, "mls-groups-create")
    });
    click(cx, handle, "mls-groups-create");
    wait_for(cx, "Create Group modal open with #mls-create-description", |cx| {
        exists(cx, handle, "mls-create-form")
            && exists(cx, handle, "mls-create-name")
            && exists(cx, handle, "mls-create-description")
            && exists(cx, handle, "mls-create-description-count")
    });
    type_into(cx, handle, "mls-create-name", "Too Long Test");
    type_into(cx, handle, "mls-create-description", &over_512);
    advance(cx, 100);
    assert_eq!(label_of(cx, handle, "mls-create-description-count").as_deref(), Some("513 / 512"));
    click(cx, handle, "mls-create-submit");
    advance(cx, 150);
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "group.create").count(),
        0,
        "> 512 chars description in Create Group must block group.create"
    );
    click(cx, handle, "mls-create-cancel");
    wait_for(cx, "Create Group modal closed", |cx| !exists(cx, handle, "mls-create-form"));

    click(cx, handle, "mls-groups-create");
    wait_for(cx, "Create Group modal reopened cleanly", |cx| {
        exists(cx, handle, "mls-create-description")
    });
    type_into(cx, handle, "mls-create-name", "Security Team");
    let create_desc = "Incident response\n24/7 E2EE channel";
    type_into(cx, handle, "mls-create-description", create_desc);
    advance(cx, 100);
    click(cx, handle, "mls-create-submit");

    wait_for(cx, "group.create sent with multiline description", |cx| {
        fake.seen().iter().any(|r| {
            r.method == "group.create"
                && r.body["name"] == "Security Team"
                && r.body["description"] == create_desc
        }) && with_store(cx, &shell, |s| {
            s.mls_group("g-created-1").map(|g| g.description.as_str()) == Some(create_desc)
        })
    });

    // =========================================================================
    // PART 6: Negative Control — Ordinary Non-Admin Member (`MEMBER_GROUP`)
    // =========================================================================
    let member_ctx = mls::context_id(MEMBER_GROUP);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(member_ctx, window, cx));
    });
    wait_for(cx, "member group header shown", |cx| exists(cx, handle, "mls-header-info"));
    click(cx, handle, "mls-header-info");
    wait_for(cx, "member Group Info hero shown", |cx| exists(cx, handle, "mls-info-hero"));

    assert!(!exists(cx, handle, "mls-info-avatar-change"), "non-admin has no Change/Replace photo");
    assert!(!exists(cx, handle, "mls-info-avatar-clear"), "non-admin has no Remove photo");
    assert!(
        !exists(cx, handle, "mls-info-add-description"),
        "non-admin has no Add group description affordance"
    );
    assert!(!exists(cx, handle, "mls-info-settings"), "non-admin has no Group settings button");

    let member_av_denied = with_store(cx, &shell, |s| {
        ramflux_desktop_core::handle_intent(
            s,
            Intent::human(IntentKind::MlsAvatarSet {
                group_id: MEMBER_GROUP.to_owned(),
                path: img_v2_png.to_string_lossy().into_owned(),
            }),
            ramflux_desktop_core::Timestamp(2_000),
        )
    });
    assert!(member_av_denied.is_err(), "non-admin MlsAvatarSet must be refused by policy");

    let member_desc_denied = with_store(cx, &shell, |s| {
        ramflux_desktop_core::handle_intent(
            s,
            Intent::human(IntentKind::MlsSettingsSet {
                group_id: MEMBER_GROUP.to_owned(),
                field: SettingsField::Description("hijack".to_owned()),
            }),
            ramflux_desktop_core::Timestamp(2_000),
        )
    });
    assert!(member_desc_denied.is_err(), "non-admin MlsSettingsSet must be refused by policy");

    fake.shutdown();
}
