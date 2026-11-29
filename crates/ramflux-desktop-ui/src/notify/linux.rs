// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The Linux sender: `org.freedesktop.Notifications` over the session bus.
//!
//! One long-lived task on the app's background executor owns one session-bus
//! connection for the life of the sender: it shows, replaces and closes
//! notifications in the order the window asked, and listens for the
//! server's `ActionInvoked` and `NotificationClosed` signals on the same
//! connection. No thread or connection is made per notification. The task
//! keeps the server id of each live [`Tag`]: showing a tag again replaces
//! that notification in place (`replaces_id`), taking it back calls
//! `CloseNotification`, and a click or a close the server reports releases
//! it. Dropping the sender ends the task and closes the connection.
//!
//! No session bus or no notification server means no notification and one
//! warning in the log; the app goes on.

use std::collections::HashMap;

use futures_lite::StreamExt as _;
use futures_lite::future;
use gpui_kit::{BackgroundExecutor, Task};
use ramflux_desktop_sdk::local::app_log;
use ramflux_desktop_sdk::local::identity::{APP_ID, APP_NAME};
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

use super::{EventSink, Notifier, PlatformEvent, Shown, Tag, Urgency, escape_markup};

const BUS_NAME: &str = "org.freedesktop.Notifications";
const OBJECT_PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
/// The action key servers invoke when the notification itself is clicked.
const DEFAULT_ACTION: &str = "default";
/// Signals queued per stream before the oldest are dropped.
const SIGNAL_QUEUE: usize = 64;

enum Command {
    Show(Tag, Box<Shown>),
    Withdraw(Vec<Tag>),
}

/// Sends through the freedesktop notifications interface.
pub struct LinuxNotifier {
    commands: async_channel::Sender<Command>,
    _worker: Task<()>,
}

impl LinuxNotifier {
    /// A sender reporting clicks and closes to `sink`; its one task runs on
    /// `executor`.
    pub fn new(sink: EventSink, executor: &BackgroundExecutor) -> Self {
        let (commands, receiver) = async_channel::unbounded();
        let worker = executor.spawn(async move {
            if let Err(error) = run(receiver, sink).await {
                app_log::warn(&format!("cannot show notifications: {error}"));
            }
        });
        Self { commands, _worker: worker }
    }
}

impl Notifier for LinuxNotifier {
    fn show(&self, tag: Tag, shown: &Shown) {
        let _ = self.commands.try_send(Command::Show(tag, Box::new(shown.clone())));
    }

    fn withdraw(&self, tags: &[Tag]) {
        let _ = self.commands.try_send(Command::Withdraw(tags.to_vec()));
    }
}

impl Drop for LinuxNotifier {
    fn drop(&mut self) {
        // The task sees the channel closed, stops and drops the connection.
        self.commands.close();
    }
}

enum Next {
    Command(Option<Command>),
    Action(Option<zbus::Result<zbus::Message>>),
    Closed(Option<zbus::Result<zbus::Message>>),
}

fn signal_rule(member: &'static str) -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(INTERFACE)?
        .member(member)?
        .build())
}

/// Live server ids, both ways.
#[derive(Default)]
struct Live {
    by_tag: HashMap<Tag, u32>,
    by_id: HashMap<u32, Tag>,
}

impl Live {
    fn insert(&mut self, tag: Tag, id: u32) {
        if let Some(old) = self.by_tag.insert(tag, id) {
            self.by_id.remove(&old);
        }
        self.by_id.insert(id, tag);
    }

    fn remove_tag(&mut self, tag: Tag) -> Option<u32> {
        let id = self.by_tag.remove(&tag)?;
        self.by_id.remove(&id);
        Some(id)
    }

    fn remove_id(&mut self, id: u32) -> Option<Tag> {
        let tag = self.by_id.remove(&id)?;
        self.by_tag.remove(&tag);
        Some(tag)
    }
}

async fn run(commands: async_channel::Receiver<Command>, sink: EventSink) -> zbus::Result<()> {
    let connection = Connection::session().await?;
    let mut actions = MessageStream::for_match_rule(
        signal_rule("ActionInvoked")?,
        &connection,
        Some(SIGNAL_QUEUE),
    )
    .await?;
    let mut closes = MessageStream::for_match_rule(
        signal_rule("NotificationClosed")?,
        &connection,
        Some(SIGNAL_QUEUE),
    )
    .await?;
    let markup = body_markup(&connection).await;
    let mut live = Live::default();
    loop {
        let next = future::or(
            async { Next::Command(commands.recv().await.ok()) },
            future::or(async { Next::Action(actions.next().await) }, async {
                Next::Closed(closes.next().await)
            }),
        )
        .await;
        match next {
            Next::Command(None) => break,
            Next::Command(Some(Command::Show(tag, shown))) => {
                let replaces = live.by_tag.get(&tag).copied().unwrap_or(0);
                match notify(&connection, replaces, &shown, markup).await {
                    Ok(id) => live.insert(tag, id),
                    Err(error) => app_log::warn(&format!("cannot show a notification: {error}")),
                }
            }
            Next::Command(Some(Command::Withdraw(tags))) => {
                for tag in tags {
                    if let Some(id) = live.remove_tag(tag) {
                        close(&connection, id).await;
                    }
                }
            }
            Next::Action(Some(Ok(message))) => {
                if let Ok((id, action)) = message.body().deserialize::<(u32, String)>()
                    && action == DEFAULT_ACTION
                    && let Some(tag) = live.remove_id(id)
                {
                    sink.send(PlatformEvent::Clicked(tag));
                    // Not every server closes a clicked notification itself.
                    close(&connection, id).await;
                }
            }
            Next::Closed(Some(Ok(message))) => {
                if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>()
                    && let Some(tag) = live.remove_id(id)
                {
                    sink.send(PlatformEvent::Closed(tag));
                }
            }
            Next::Action(None) | Next::Closed(None) => break,
            Next::Action(Some(Err(_))) | Next::Closed(Some(Err(_))) => {}
        }
    }
    Ok(())
}

/// Whether the server interprets body markup. Unknown counts as yes:
/// escaping shows entities as text on a plain server, which is safer than
/// letting a markup server interpret message text.
async fn body_markup(connection: &Connection) -> bool {
    let capabilities = async {
        connection
            .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "GetCapabilities", &())
            .await?
            .body()
            .deserialize::<Vec<String>>()
    };
    capabilities.await.map_or(true, |caps| caps.iter().any(|c| c == "body-markup"))
}

async fn notify(
    connection: &Connection,
    replaces: u32,
    shown: &Shown,
    markup: bool,
) -> zbus::Result<u32> {
    let body = if markup { escape_markup(&shown.body) } else { shown.body.clone() };
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("desktop-entry", Value::from(APP_ID));
    hints.insert("transient", Value::from(shown.transient));
    hints.insert(
        "urgency",
        Value::from(match shown.urgency {
            Urgency::Normal => 1u8,
            Urgency::Critical => 2u8,
        }),
    );
    let actions = [DEFAULT_ACTION, shown.open_label.as_str()];
    connection
        .call_method(
            Some(BUS_NAME),
            OBJECT_PATH,
            Some(INTERFACE),
            "Notify",
            &(
                APP_NAME,
                replaces,
                APP_ID,
                shown.summary.as_str(),
                body.as_str(),
                &actions[..],
                hints,
                -1i32,
            ),
        )
        .await?
        .body()
        .deserialize::<u32>()
}

async fn close(connection: &Connection, id: u32) {
    let closed = connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "CloseNotification", &(id,))
        .await;
    if let Err(error) = closed {
        app_log::warn(&format!("cannot take back a notification: {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::Live;

    #[test]
    fn live_ids_are_released_both_ways() {
        let mut live = Live::default();
        live.insert(1, 40);
        live.insert(1, 41);
        assert_eq!(live.by_id.len(), 1, "a replaced id is forgotten");
        assert_eq!(live.remove_id(41), Some(1));
        assert!(live.by_tag.is_empty() && live.by_id.is_empty());
        live.insert(2, 50);
        assert_eq!(live.remove_tag(2), Some(50));
        assert_eq!(live.remove_tag(2), None);
    }
}
