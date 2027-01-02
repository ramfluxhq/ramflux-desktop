// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The objects dock: every transfer in a table (name, direction, progress,
//! state) with the actions its state allows (pull, save, retry).

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, Render, Subscription, Window, div, px,
};
use ramflux_desktop_core::{
    Direction, Listing, Object, ObjectAction, TransferState, UiEventKind, selectors,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::space;

use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr};
use crate::ids::domain_id;
use crate::moments::save_with_dialog;
use crate::style::DesignButton as _;

const COLUMNS: [(&str, &str, f32); 5] = [
    ("name", "dock.objects.name", 128.),
    ("direction", "dock.objects.direction", 52.),
    ("progress", "dock.objects.progress", 52.),
    ("state", "dock.objects.state", 64.),
    ("actions", "dock.objects.actions", 92.),
];

/// Table rows and how to emit their actions.
pub struct ObjectsDelegate {
    rows: Vec<Object>,
    sink: EventSink,
}

impl TableDelegate for ObjectsDelegate {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (key, label, width) = COLUMNS[col_ix];
        Column::new(key, tr(label)).width(px(width))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(object) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        match COLUMNS[col_ix].0 {
            "name" => div().truncate().child(object.label()).into_any_element(),
            "direction" => div().child(i18n::direction(object.direction)).into_any_element(),
            "progress" => {
                div().child(i18n::percent(f64::from(object.progress()))).into_any_element()
            }
            "state" => div()
                .text_color(match object.transfer {
                    TransferState::Failed { .. } => cx.theme().danger,
                    _ => cx.theme().foreground,
                })
                .child(i18n::transfer(&object.transfer))
                .into_any_element(),
            _ => actions(object, &self.sink, cx.theme().foreground),
        }
    }
}

fn actions(object: &Object, sink: &EventSink, border: gpui_kit::Hsla) -> AnyElement {
    if matches!(object.transfer, TransferState::SendStopped) {
        return h_flex()
            .gap(space(1.))
            .child(action_button(
                object,
                sink,
                border,
                ("delete", "confirm.media.delete_accept"),
                ObjectAction::Cancel,
            ))
            .child(action_button(
                object,
                sink,
                border,
                ("remove", "moment.message.media.remove_local"),
                ObjectAction::Remove,
            ))
            .into_any_element();
    }
    if matches!(object.transfer, TransferState::NotDeleted { .. }) {
        // A delete for everyone that did not finish (also one an earlier run
        // left, which has no conversation to be shown in): Retry, or remove
        // it from this device.
        return h_flex()
            .gap(space(1.))
            .child(action_button(
                object,
                sink,
                border,
                ("retry", "moment.object.retry"),
                ObjectAction::Retry,
            ))
            .child(action_button(
                object,
                sink,
                border,
                ("remove", "moment.message.media.remove_local"),
                ObjectAction::Remove,
            ))
            .into_any_element();
    }
    let action = match (&object.transfer, object.direction) {
        (TransferState::Queued, _) if object.local_path.is_none() => {
            Some(("pull", "moment.object.pull", ObjectAction::Pull))
        }
        (TransferState::Complete, Direction::Inbound) if object.saved_to.is_none() => {
            return Button::new(domain_id("objects-save", &object.id))
                .design_secondary_compact()
                .border_color(border)
                .design_label(tr("moment.object.save"))
                .on_click(save_with_dialog(sink, object))
                .into_any_element();
        }
        (TransferState::Failed { .. }, _) => {
            Some(("retry", "moment.object.retry", ObjectAction::Retry))
        }
        (TransferState::Paused { .. }, _) => {
            Some(("resume", "moment.message.media.resume", ObjectAction::Resume))
        }
        (TransferState::Transferring { .. }, Direction::Outbound) => {
            Some(("pause", "moment.message.media.pause", ObjectAction::Pause))
        }
        _ => None,
    };
    let Some((key, label, action)) = action else {
        return div().into_any_element();
    };
    action_button(object, sink, border, (key, label), action)
}

fn action_button(
    object: &Object,
    sink: &EventSink,
    border: gpui_kit::Hsla,
    (key, label): (&str, &str),
    action: ObjectAction,
) -> AnyElement {
    let sink = sink.clone();
    let object_id = object.id.clone();
    Button::new(domain_id(&format!("objects-{key}"), &object.id))
        .design_secondary_compact()
        .border_color(border)
        .design_label(tr(label))
        .on_click(move |_, window, cx| {
            sink.emit(
                UiEventKind::ObjectActionPressed {
                    object_id: object_id.clone(),
                    action: action.clone(),
                },
                window,
                cx,
            );
        })
        .into_any_element()
}

/// The objects dock content.
pub struct ObjectsDock {
    store: Entity<StoreHandle>,
    table: Entity<TableState<ObjectsDelegate>>,
    _subscriptions: [Subscription; 2],
}

impl ObjectsDock {
    /// A dock over `store`, emitting through `sink` (scoped to the dock).
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows = selectors::objects(store.read(cx).store()).into_iter().cloned().collect();
        let table = cx.new(|cx| TableState::new(ObjectsDelegate { rows, sink }, window, cx));
        let subscription = cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
            if let StoreEvent::Changed(changes) = event
                && (changes.is_reset()
                    || changes.touches_listings()
                    || !changes.domain().objects.is_empty())
            {
                let rows: Vec<Object> =
                    selectors::objects(store.read(cx).store()).into_iter().cloned().collect();
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().rows = rows;
                    table.refresh(cx);
                });
                cx.notify();
            }
        });
        // The column headers are kept by the table; translate them again.
        let locale = crate::i18n::observe_locale(window, cx, |this, _, cx| {
            this.table.update(cx, |table, cx| table.refresh(cx));
        });
        Self { store, table, _subscriptions: [subscription, locale] }
    }

    /// Ids of the listed objects, in table order.
    pub fn object_ids(&self, cx: &App) -> Vec<String> {
        self.table.read(cx).delegate().rows.iter().map(|o| o.id.to_string()).collect()
    }
}

impl Render for ObjectsDock {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx).store();
        let empty = selectors::objects(store).is_empty();
        let state = crate::list_state::of(store, Listing::Objects, empty);
        let palette = ramflux_desktop_navigation::palette(cx);
        let rem = |px: f32| gpui_kit::rems(px / 15.0);
        let sink = self.table.read(cx).delegate().sink.clone();
        let rows = self.table.read(cx).delegate().rows.clone();
        // Design H01: what each column means, then one card per file — its
        // name, direction and size, progress, its state and the one action
        // it allows.
        let cards = rows.iter().map(|object| {
            let measured = matches!(object.transfer, TransferState::Transferring { .. });
            let failed = matches!(object.transfer, TransferState::Failed { .. });
            let state_text = i18n::transfer(&object.transfer);
            v_flex()
                .id(domain_id("objects-card", &object.id))
                .gap(space(2.))
                .py(space(3.))
                .border_b_1()
                .border_color(palette.line)
                .child(
                    div()
                        .truncate()
                        .text_size(rem(palette.size_body))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(object.label()),
                )
                .child(
                    h_flex()
                        .gap(space(3.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_size(rem(palette.size_body)).child(i18n::join(
                                    &i18n::direction(object.direction),
                                    &i18n::size(object.size),
                                )))
                                .child(
                                    div()
                                        .text_size(rem(palette.size_meta))
                                        .text_color(if failed {
                                            palette.danger
                                        } else {
                                            palette.secondary
                                        })
                                        .child(i18n::join(
                                            &i18n::percent(f64::from(object.progress())),
                                            &state_text,
                                        )),
                                ),
                        )
                        .when(failed || measured, |row| {
                            row.child(
                                div()
                                    .px(space(2.))
                                    .py(rem(4.0))
                                    .rounded(rem(palette.radius_chip))
                                    .bg(palette.surface)
                                    .text_size(rem(palette.size_meta))
                                    .child(state_text.clone()),
                            )
                        })
                        .child(actions(object, &sink, palette.text)),
                )
                .when(measured, |card| {
                    // Lossy by design: the bar is only displayed.
                    #[allow(clippy::cast_precision_loss)]
                    let percent = object.progress() * 100.0;
                    card.child(
                        gpui_kit::component::progress::Progress::new(domain_id(
                            "objects-progress",
                            &object.id,
                        ))
                        .value(percent),
                    )
                })
        });
        v_flex()
            .id("dock-objects")
            .size_full()
            .min_h_0()
            .children(crate::list_state::placeholder(
                "objects-list-state",
                state,
                "dock.objects.empty",
                cx,
            ))
            .when(!empty, |col| {
                col.child(
                    v_flex()
                        .id("objects-cards")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px(rem(20.0))
                        .child(
                            div()
                                .text_size(rem(palette.size_meta))
                                .text_color(palette.secondary)
                                .child(
                                    COLUMNS
                                        .iter()
                                        .skip(1)
                                        .fold(tr(COLUMNS[0].1), |line, (_, key, _)| {
                                            i18n::join(&line, &tr(key))
                                        }),
                                ),
                        )
                        .children(cards),
                )
            })
    }
}
