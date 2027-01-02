// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! UI layout and interaction regression tests for conversation polish:
//! - scroll-to-bottom button anchored bottom-right, never centered over timeline copy;
//! - quick reaction capsule hides hover action bar (no double-stacking) and clamps
//!   strictly inside the chat viewport bounds for both outgoing and incoming bubbles (including
//!   the expanded `+` full emoji picker);
//! - agent `TaskCard` keeps proportional bubble width, renders exactly one status
//!   badge (`#row-state`), uses a 2 px hairline progress bar when active, and omits it when done;
//! - Group Info drawer places Refresh in the header beside Close, separates navigation
//!   rows in `#mls-info-entries`, and renders divided Details rows.

mod common;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, px};
use ramflux_desktop_core::TaskState;

#[gpui_kit::test]
fn scroll_to_bottom_anchors_bottom_right_clear_of_center_timeline(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    show_context(cx, handle, &shell, "c-team");

    // Inject enough messages so the timeline overflows vertically and can scroll up.
    let store = store_handle(cx, &shell);
    let now = with_store(cx, &shell, |s| {
        s.context(&ramflux_desktop_core::ContextId::new("c-team"))
            .and_then(|c| c.last_activity)
            .unwrap_or(ramflux_desktop_core::Timestamp(1_735_000_000_000))
    });
    cx.update(|cx| {
        store.update(cx, |handle, _| {
            let mock = handle.mock_mut().expect("scenario mock");
            for i in 0..30_u64 {
                mock.inject(
                    0,
                    ramflux_desktop_core::DomainEvent::MomentAdded(Box::new(
                        ramflux_desktop_core::Moment {
                            journal: None,
                            order: Some(ramflux_desktop_core::OrderKey {
                                hlc: 900_000 + i,
                                author: "peer".to_owned(),
                                device_sequence: 900_000 + i,
                            }),
                            id: ramflux_desktop_core::MomentId::new(format!("m-scroll-{i}")),
                            context_id: ramflux_desktop_core::ContextId::new("c-team"),
                            origin: ramflux_desktop_core::ParticipantId::new("p-sara"),
                            at: ramflux_desktop_core::Timestamp(now.0 + (i as i64 + 1) * 1_000),
                            kind: ramflux_desktop_core::MomentKind::Message(
                                ramflux_desktop_core::MessagePayload {
                                    text: format!(
                                        "Scroll filler line {i} for bottom-right jump test"
                                    ),
                                    receipt: ramflux_desktop_core::Receipt::Sent,
                                    ..Default::default()
                                },
                            ),
                            lifecycle: ramflux_desktop_core::Lifecycle::Done,
                        },
                    )),
                );
            }
        });
    });
    advance(cx, 100);

    let ws = workspace(cx, &shell);
    let conv = cx.update(|cx| ws.read(cx).conversation().clone());
    // Scroll to the top of the timeline so `is_scrolled_up()` becomes true.
    cx.update(|cx| {
        conv.update(cx, |c, cx| {
            c.scroller().update(cx, |state, cx| {
                let _ = state.scroll_to_item(0, cx);
            });
        });
    });
    cx.run_until_parked();

    let (host, jump) = in_window(cx, handle, |window, _| {
        let host = window.find("conversation-scroller-host").bounds();
        let jump = window.find("conversation-jump-to-latest").bounds();
        (host, jump)
    });

    assert!(
        jump.center().x > host.center().x + px(80.0),
        "jump button ({:?}) must anchor bottom-right, never centered over timeline ({:?})",
        jump,
        host
    );
    assert!(jump.right() <= host.right(), "jump button stays within right chat viewport edge");
    assert!(jump.bottom() <= host.bottom(), "jump button stays within bottom chat viewport edge");
    assert!(
        jump.center().y > host.center().y,
        "jump button sits in the bottom region above the composer"
    );

    // Negative control: clicking jump-to-latest scrolls to end and hides the button.
    click(cx, handle, "conversation-jump-to-latest");
    assert!(
        !exists(cx, handle, "conversation-jump-to-latest"),
        "jump button hides once scrolled to latest"
    );
}

#[gpui_kit::test]
fn reaction_quick_pill_hides_hover_bar_and_clamps_within_chat_viewport(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    show_context(cx, handle, &shell, "c-team");

    // Pick one live outbound message (right side) and one live incoming message (left side).
    let (outbound_id, incoming_id) = with_store(cx, &shell, |store| {
        let me = ramflux_desktop_core::selectors::self_participant(store);
        let ctx = ramflux_desktop_core::ContextId::new("c-team");
        let mut out_id = None;
        let mut in_id = None;
        for m in store.context_moments(&ctx) {
            if let ramflux_desktop_core::MomentKind::Message(p) = &m.kind
                && !p.tombstone
            {
                if me.as_ref() == Some(&m.origin) {
                    out_id = Some(m.id.to_string());
                } else {
                    in_id = Some(m.id.to_string());
                }
            }
        }
        (out_id.expect("outbound message in c-team"), in_id.expect("incoming message in c-team"))
    });
    for row_id in [outbound_id, incoming_id] {
        let scope = format!("moment-{row_id}");
        let ws = workspace(cx, &shell);
        let conv = cx.update(|cx| ws.read(cx).conversation().clone());
        cx.update(|cx| {
            conv.update(cx, |c, cx| {
                c.focus_moment(&ramflux_desktop_core::MomentId::new(row_id.clone()), cx);
            });
        });
        cx.run_until_parked();

        assert!(
            exists_in(cx, handle, &scope, "message-hover-bar"),
            "hover bar exists before reaction pill opens on {row_id}"
        );
        click_in(cx, handle, &scope, "message-react-trigger");

        // Negative control: hover action bar MUST be absent while quick pill is open (no double-stacking).
        assert!(
            !exists_in(cx, handle, &scope, "message-hover-bar"),
            "hover bar must hide while quick reaction capsule is open on {row_id}"
        );
        assert!(
            exists(cx, handle, "reaction-quick-pill") && exists(cx, handle, "reaction-quick-more"),
            "quick reaction pill opens on {row_id}"
        );

        let (host, pill) = in_window(cx, handle, |window, _| {
            (
                window.find("conversation-scroller-host").bounds(),
                window.find("reaction-quick-pill").bounds(),
            )
        });
        assert!(
            pill.left() >= host.left() && pill.right() <= host.right(),
            "quick pill ({pill:?}) must clamp horizontally within chat viewport ({host:?}) for {row_id}"
        );
        assert!(
            pill.top() >= host.top() && pill.bottom() <= host.bottom(),
            "quick pill ({pill:?}) must stay vertically within chat viewport ({host:?}) for {row_id}"
        );

        // Expand `+` full emoji picker: hover bar stays hidden and full picker stays inside chat viewport.
        click(cx, handle, "reaction-quick-more");
        assert!(
            !exists_in(cx, handle, &scope, "message-hover-bar"),
            "hover bar must stay hidden while full emoji picker is open on {row_id}"
        );
        let (host, picker) = in_window(cx, handle, |window, _| {
            (
                window.find("conversation-scroller-host").bounds(),
                window.find("reaction-emoji-picker").bounds(),
            )
        });
        assert!(
            picker.left() >= host.left() && picker.right() <= host.right(),
            "expanded picker ({picker:?}) must clamp horizontally within chat viewport ({host:?}) for {row_id}"
        );

        // Escape dismisses the reaction overlay and restores the hover bar cleanly.
        in_window(cx, handle, |window, cx| window.press("escape", cx));
        assert!(!exists(cx, handle, "reaction-emoji-picker"), "Escape closes expanded picker");
        assert!(!exists(cx, handle, "reaction-quick-pill"), "Escape closes quick pill");
        assert!(
            exists_in(cx, handle, &scope, "message-hover-bar"),
            "hover bar returns after reaction overlay closes on {row_id}"
        );
    }
}

#[gpui_kit::test]
fn task_card_is_compact_has_single_status_badge_and_omits_bar_when_done(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s10_ai_participant");
    advance(cx, 200);
    show_context(cx, handle, &shell, "c-launch");
    type_into(cx, handle, "composer-input", "@Orbit can you check the launch checklist?");
    click(cx, handle, "composer-send");
    advance(cx, 1_100);

    // Start the proposal so it advances to NeedsMe (active hairline bar shown).
    click_in(cx, handle, "moment-m-task", "task-start");
    advance(cx, 2_000);
    let state = with_store(cx, &shell, |s| {
        s.task(&ramflux_desktop_core::TaskId::new("t-launch")).map(|t| t.state)
    });
    assert_eq!(state, Some(TaskState::NeedsMe));

    let (badge_count, card_w, bar_h) = in_window(cx, handle, |window, _| {
        let within = window.within("moment-m-task");
        let badges = within.find_all("row-state").len();
        let card = within.find("task-progress").bounds();
        let bar = within.find("task-bar").bounds();
        (badges, card.size.width, bar.size.height)
    });
    assert_eq!(badge_count, 1, "TaskCard must render exactly one status badge (#row-state)");
    assert!(card_w <= px(490.0), "TaskCard width ({card_w:?}) must stay proportional, not 880 px");
    assert!(bar_h <= px(4.0), "active progress indicator ({bar_h:?}) must be a subtle hairline");

    // Approve step -> task finishes in Done state: bar must disappear while single badge remains.
    click_in(cx, handle, "moment-m-task", "step-approve");
    tap_confirm(cx, handle);
    advance(cx, 1_500);
    let final_state = with_store(cx, &shell, |s| {
        s.task(&ramflux_desktop_core::TaskId::new("t-launch")).map(|t| t.state)
    });
    assert_eq!(final_state, Some(TaskState::Done));
    let done_badges = in_window(cx, handle, |window, _| {
        window.within("moment-m-task").find_all("row-state").len()
    });
    assert_eq!(done_badges, 1, "completed TaskCard still renders exactly one Done badge");
    assert!(
        !exists_in(cx, handle, "moment-m-task", "task-bar"),
        "completed TaskCard must omit the progress bar"
    );
}

#[gpui_kit::test]
fn mls_group_info_places_refresh_in_header_and_divides_details_card(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s12_mls_groups");
    advance(cx, 1_500);
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(ramflux_desktop_ui::workspace::WorkspaceRoute::Groups, window, cx)
        });
    });
    advance(cx, 1_500);
    let id = ramflux_desktop_core::mls_group::context_id("g-design");
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(id, window, cx));
    });
    advance(cx, 600);

    click(cx, handle, "mls-header-info");
    advance(cx, 500);

    assert!(exists(cx, handle, "mls-info-details-card"), "Details card renders");
    assert!(
        exists_in(cx, handle, "inspector-title-row", "mls-info-refresh"),
        "Refresh icon button sits in the Group Info drawer header beside Close"
    );
    assert!(
        !exists_in(cx, handle, "mls-info-entries", "mls-info-refresh"),
        "Refresh must NOT mix with navigation rows inside #mls-info-entries"
    );
    assert!(
        exists_in(cx, handle, "mls-info-entries", "mls-info-members"),
        "Members navigation row stays in #mls-info-entries"
    );
}
