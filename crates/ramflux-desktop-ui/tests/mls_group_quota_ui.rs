// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Regression tests ensuring MLS group daily post/commit/first-day quota bars
//! are never rendered in the Desktop UI (even when legacy quota fields arrive
//! on the wire), while `group.list` / `group.info` remain resilient when
//! `quota` is omitted or `null`, privacy delay ETA still renders, and transient
//! `rate_limited` wording stays neutral across all shipped beta locales.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_core::mls_group::context_id;
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n::{self, tr, tr_args};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const ACCOUNT_ID: &str = "acct-main";
const ACCOUNT_ANCHOR: &str = "anchor-main";
const GROUP_LEGACY: &str = "g-legacy-quota";
const GROUP_ABSENT: &str = "g-absent-quota";
const GROUP_NULL: &str = "g-null-quota";

fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    mut cond: impl FnMut(&mut TestAppContext) -> bool,
) {
    let limit = std::time::Instant::now() + WAIT_LIMIT;
    while !cond(cx) {
        assert!(std::time::Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 50);
    }
}

fn group_payload(group_id: &str, name: &str) -> Value {
    let future_ms = 9_999_999_999_000_i64;
    match group_id {
        GROUP_LEGACY => json!({
            "group_id": group_id,
            "name": name,
            "tier": 1000,
            "members": 4,
            "leaves": 0,
            "agents": 0,
            "approval": false,
            "my_role": "owner",
            "host_node": "node.example",
            "push": "mentions_replies",
            "privacy_delay": null,
            "quota": {
                "post": { "limit": 20, "remaining": 0, "first_day": true, "resets_at": future_ms },
                "commit": { "limit": 20, "remaining": 1, "first_day": false, "resets_at": future_ms }
            },
            "last_log_seq": 1,
            "warnings": [],
            "unread": 0,
            "unread_mentions": 0,
            "read_log_seq": 1
        }),
        GROUP_ABSENT => json!({
            "group_id": group_id,
            "name": name,
            "tier": 1000,
            "members": 4,
            "leaves": 0,
            "agents": 0,
            "approval": false,
            "my_role": "owner",
            "host_node": "node.example",
            "push": "mentions_replies",
            "privacy_delay": { "send_after": future_ms },
            "last_log_seq": 1,
            "warnings": [],
            "unread": 0,
            "unread_mentions": 0,
            "read_log_seq": 1
        }),
        _ => json!({
            "group_id": group_id,
            "name": name,
            "tier": 1000,
            "members": 4,
            "leaves": 0,
            "agents": 0,
            "approval": false,
            "my_role": "owner",
            "host_node": "node.example",
            "push": "mentions_replies",
            "privacy_delay": null,
            "quota": null,
            "last_log_seq": 1,
            "warnings": [],
            "unread": 0,
            "unread_mentions": 0,
            "read_log_seq": 1
        }),
    }
}

fn live_quota_fixture(cx: &mut TestAppContext) -> (FakeBus, common::Opened) {
    let path = socket_path("mls-quota-ui");
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(json!({
            "active_account_id": ACCOUNT_ID,
            "accounts": [{ "id": ACCOUNT_ID, "display_name": "Owner", "locked": false }],
            "account_details": [{
                "id": ACCOUNT_ID,
                "local_account_id": ACCOUNT_ID,
                "account_anchor": ACCOUNT_ANCHOR,
                "kind": "human",
                "display_name": "Owner",
                "state": "unlocked",
                "networking": "live",
                "locked": false
            }]
        })),
        "account.status" => {
            let mut s = frames.get(method).cloned().unwrap_or(json!({}));
            s["networking"] = json!("live");
            s["authority_blocked"] = json!(false);
            Reply::Ok(s)
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "generation": 1
        })),
        "group.list" => Reply::Ok(json!({
            "groups": [
                group_payload(GROUP_LEGACY, "Legacy Quota Group"),
                group_payload(GROUP_ABSENT, "Absent Quota Group"),
                group_payload(GROUP_NULL, "Null Quota Group")
            ],
            "cursor": null
        })),
        "group.info" => {
            let gid = body["group_id"].as_str().unwrap_or(GROUP_LEGACY);
            let name = match gid {
                GROUP_LEGACY => "Legacy Quota Group",
                GROUP_ABSENT => "Absent Quota Group",
                _ => "Null Quota Group",
            };
            Reply::Ok(group_payload(gid, name))
        }
        "group.history" => Reply::Ok(json!({
            "posts": [],
            "floor_log_seq": 1,
            "last_log_seq": 1,
            "more": false
        })),
        "group.members" => Reply::Ok(json!({
            "rows": [{
                "anchor": ACCOUNT_ANCHOR,
                "display": "Owner",
                "role": "owner",
                "ai_flag": false,
                "devices": 1,
                "is_me": true
            }],
            "cursor": null
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let opened = open_at(cx, options, 1280., 960.);
    (fake, opened)
}

#[gpui_kit::test]
fn group_conversation_and_info_never_render_daily_quota_bars_and_handle_missing_or_null_quota(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (fake, (handle, shell)) = live_quota_fixture(cx);

    wait_for(cx, "all three groups loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group(GROUP_LEGACY).is_some()
                && s.mls_group(GROUP_ABSENT).is_some()
                && s.mls_group(GROUP_NULL).is_some()
        })
    });

    // Verify wire parsing preserved legacy values in store while absent/null decoded to None.
    with_store(cx, &shell, |s| {
        let legacy = s.mls_group(GROUP_LEGACY).expect("legacy group");
        assert!(legacy.quota_post.is_some());
        assert!(legacy.quota_commit.is_some());
        let absent = s.mls_group(GROUP_ABSENT).expect("absent quota group");
        assert_eq!(absent.quota_post, None);
        assert_eq!(absent.quota_commit, None);
        let null_q = s.mls_group(GROUP_NULL).expect("null quota group");
        assert_eq!(null_q.quota_post, None);
        assert_eq!(null_q.quota_commit, None);
    });

    let ws = workspace(cx, &shell);

    // 1. Legacy quota group: UI must NEVER render post quota bar, reset bar, or commit quota bar.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id(GROUP_LEGACY), window, cx);
        });
    });
    wait_for(cx, "legacy group header", |cx| exists(cx, handle, "mls-header-info"));
    assert!(!exists(cx, handle, "mls-quota-strip"));
    assert!(!exists(cx, handle, "mls-quota-post"));
    assert!(!exists(cx, handle, "mls-quota-resets"));
    assert!(!exists(cx, handle, "mls-privacy-delay-strip"));
    assert!(!exists(cx, handle, "mls-privacy-eta"));

    click(cx, handle, "mls-header-info");
    wait_for(cx, "legacy group info drawer", |cx| exists(cx, handle, "mls-info-name"));
    assert!(!exists(cx, handle, "mls-info-commit-quota"));

    // 2. Absent quota group with privacy delay: loads cleanly, shows privacy ETA, no quota bar.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.show_mls_group(context_id(GROUP_ABSENT), window, cx);
        });
    });
    wait_for(cx, "privacy delay eta rendered", |cx| exists(cx, handle, "mls-privacy-eta"));
    assert!(exists(cx, handle, "mls-privacy-delay-strip"));
    assert!(!exists(cx, handle, "mls-quota-post"));
    assert!(!exists(cx, handle, "mls-quota-resets"));

    click(cx, handle, "mls-header-info");
    wait_for(cx, "absent quota info drawer", |cx| exists(cx, handle, "mls-info-privacy-delay"));
    assert!(!exists(cx, handle, "mls-info-commit-quota"));

    // 3. Null quota group: loads cleanly, no quota bar or privacy delay bar.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.show_mls_group(context_id(GROUP_NULL), window, cx);
        });
    });
    wait_for(cx, "null quota group loaded", |cx| {
        exists(cx, handle, "mls-header-info") && !exists(cx, handle, "mls-privacy-eta")
    });
    assert!(!exists(cx, handle, "mls-quota-post"));
    assert!(!exists(cx, handle, "mls-quota-resets"));

    click(cx, handle, "mls-header-info");
    wait_for(cx, "null quota info drawer", |cx| exists(cx, handle, "mls-info-name"));
    assert!(!exists(cx, handle, "mls-info-commit-quota"));

    fake.shutdown();
}

#[test]
fn rate_limited_wording_is_neutral_temporary_busy_across_beta_locales() {
    let _locale = locale_guard();
    let forbidden_phrases = [
        "daily limit",
        "first day",
        "l\u{00ed}mite diario",
        "primer d\u{00ed}a",
        "\u{4eca}\u{65e5}\u{4e0a}\u{9650}",
        "\u{7b2c}\u{4e00}\u{5929}",
        "1 \u{65e5}\u{306e}\u{4e0a}\u{9650}",
        "\u{521d}\u{65e5}",
        "\u{c77c}\u{c77c} \u{d55c}\u{b3c4}",
        "\u{ccab}\u{b0a0}",
    ];
    for tag in ["en", "zh-CN", "zh-TW", "ja", "ko", "es"] {
        i18n::set_locale(tag);
        let timed = tr_args("group.send.rate_limited", &[("time", "12:00")]);
        let no_reset = tr("group.send.rate_limited.no_reset");
        let error = tr("group.error.rate_limited");
        assert!(timed.contains("12:00"), "{tag}: timed wording must include time: {timed}");
        for text in [&timed, &no_reset, &error] {
            let lower = text.to_lowercase();
            assert!(!lower.starts_with("group."), "{tag}: missing translation: {text}");
            for phrase in forbidden_phrases {
                assert!(
                    !lower.contains(phrase),
                    "{tag}: rate-limited wording must not mention daily/first-day quota: {text}"
                );
            }
        }
    }
    i18n::set_locale("en");
    for removed_key in [
        "group.quota.commit",
        "group.quota.post",
        "group.quota.post_first_day",
        "group.quota.resets",
        "group.send.rate_limited.first_day",
    ] {
        assert_eq!(tr(removed_key).as_ref(), removed_key, "{removed_key} should be removed");
    }
}
