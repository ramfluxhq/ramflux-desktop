// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
//! it.
//!
//! Signals are accepted only from the server: the match rules name the
//! server's well-known name (the bus matches it against the current owner)
//! and object path, and each signal's sender is checked against the owner
//! the task tracks through `NameOwnerChanged` ([`super::server`]). A server
//! that restarts or goes away takes its cards with it: they are reported as
//! closed.
//!
//! At quit ([`Notifier::finish`]) the task closes every live notification
//! and then ends; dropping the sender also ends it.
//!
//! No session bus or no notification server means no notification, one
//! warning in the log and an "unavailable" state Settings shows; the app
//! goes on.

use std::collections::HashMap;

use futures_lite::StreamExt as _;
use futures_lite::future;
use gpui_kit::{BackgroundExecutor, Task};
use ramflux_desktop_sdk::local::app_log;
use ramflux_desktop_sdk::local::identity::{APP_ID, APP_NAME};
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

use super::server::{OBJECT_PATH, Server};
use super::{
    Admitted, EventSink, Finish, Notifier, Permission, PlatformEvent, Shown, Tag, Urgency,
    escape_markup,
};

const BUS_NAME: &str = "org.freedesktop.Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";
/// The action key servers invoke when the notification itself is clicked.
const DEFAULT_ACTION: &str = "default";
/// Signals queued per stream before the oldest are dropped.
const SIGNAL_QUEUE: usize = 64;

enum Command {
    Show(Tag, Box<Shown>),
    Withdraw(Vec<Tag>),
    /// Close everything live, answer, and end.
    Finish(async_channel::Sender<()>),
}

/// Sends through the freedesktop notifications interface.
pub struct LinuxNotifier {
    commands: async_channel::Sender<Command>,
    _worker: Task<()>,
}

impl LinuxNotifier {
    /// A sender reporting clicks, closes and availability to `sink`; its one
    /// task runs on `executor`.
    pub fn start(sink: EventSink, executor: &BackgroundExecutor) -> Box<dyn Notifier> {
        let (commands, receiver) = async_channel::unbounded();
        let worker = executor.spawn(async move {
            if let Err(error) = run(receiver, &sink).await {
                app_log::warn(&format!("cannot show notifications: {error}"));
                sink.send(PlatformEvent::Permission(Permission::Unavailable));
            }
        });
        Box::new(Self { commands, _worker: worker })
    }
}

impl Notifier for LinuxNotifier {
    fn show(&self, tag: Tag, admitted: &Admitted) {
        let _ = self.commands.try_send(Command::Show(tag, Box::new(admitted.shown().clone())));
    }

    fn withdraw(&self, tags: &[Tag]) {
        let _ = self.commands.try_send(Command::Withdraw(tags.to_vec()));
    }

    fn finish(&self) -> Finish {
        let (done, finished) = async_channel::bounded(1);
        let _ = self.commands.try_send(Command::Finish(done));
        // Resolves when the task answers, or at once when it has ended (the
        // answer's sender is dropped with the command).
        Box::pin(async move {
            let _ = finished.recv().await;
        })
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
    Owner(Option<zbus::Result<zbus::Message>>),
}

/// A rule for the server's `member` signal, from the server's name and path
/// only.
fn signal_rule(member: &'static str) -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BUS_NAME)?
        .path(OBJECT_PATH)?
        .interface(INTERFACE)?
        .member(member)?
        .build())
}

/// A rule for the bus's `NameOwnerChanged` about the server's name.
fn owner_rule() -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(DBUS_NAME)?
        .path(DBUS_PATH)?
        .interface(DBUS_INTERFACE)?
        .member("NameOwnerChanged")?
        .arg(0, BUS_NAME)?
        .build())
}

/// The sender and path of a signal, for [`Server::accepts`].
fn origin(message: &zbus::Message) -> (Option<String>, Option<String>) {
    let header = message.header();
    (header.sender().map(|s| s.as_str().to_owned()), header.path().map(|p| p.as_str().to_owned()))
}

/// The unique name that owns the server's name now, if any.
async fn name_owner(connection: &Connection) -> Option<String> {
    let owner = async {
        connection
            .call_method(
                Some(DBUS_NAME),
                DBUS_PATH,
                Some(DBUS_INTERFACE),
                "GetNameOwner",
                &(BUS_NAME,),
            )
            .await?
            .body()
            .deserialize::<String>()
    };
    owner.await.ok()
}

async fn run(commands: async_channel::Receiver<Command>, sink: &EventSink) -> zbus::Result<()> {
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
    let mut owners =
        MessageStream::for_match_rule(owner_rule()?, &connection, Some(SIGNAL_QUEUE)).await?;
    let mut server = Server::default();
    // Subscribed first, then asked: an owner change in between is not lost.
    server.owner_changed(name_owner(&connection).await.as_deref());
    let answered = capabilities(&connection).await;
    let markup = body_markup(&answered);
    // Whether the server answered last time; Settings says when none does.
    let mut available = Some(answered.is_ok());
    if answered.is_err() {
        app_log::warn("no notification server answers");
        sink.send(PlatformEvent::Permission(Permission::Unavailable));
    }
    loop {
        let next = future::or(
            async { Next::Command(commands.recv().await.ok()) },
            future::or(
                async { Next::Action(actions.next().await) },
                future::or(async { Next::Closed(closes.next().await) }, async {
                    Next::Owner(owners.next().await)
                }),
            ),
        )
        .await;
        match next {
            Next::Command(None) => break,
            Next::Command(Some(Command::Show(tag, shown))) => {
                let replaces = server.id_of(tag).unwrap_or(0);
                let shown_now = notify(&connection, replaces, &shown, markup).await;
                let ok = shown_now.is_ok();
                match shown_now {
                    Ok((id, from)) => {
                        server.replied_from(from.as_deref());
                        server.insert(tag, id);
                    }
                    Err(error) => app_log::warn(&format!("cannot show a notification: {error}")),
                }
                if available != Some(ok) {
                    available = Some(ok);
                    let permission = if ok { Permission::Granted } else { Permission::Unavailable };
                    sink.send(PlatformEvent::Permission(permission));
                }
            }
            Next::Command(Some(Command::Withdraw(tags))) => {
                for tag in tags {
                    if let Some(id) = server.remove_tag(tag) {
                        close(&connection, id).await;
                    }
                }
            }
            Next::Command(Some(Command::Finish(done))) => {
                for id in server.drain_ids() {
                    close(&connection, id).await;
                }
                let _ = done.try_send(());
                break;
            }
            Next::Action(Some(Ok(message))) => {
                let (sender, path) = origin(&message);
                if server.accepts(sender.as_deref(), path.as_deref())
                    && let Ok((id, action)) = message.body().deserialize::<(u32, String)>()
                    && action == DEFAULT_ACTION
                    && let Some(tag) = server.remove_id(id)
                {
                    sink.send(PlatformEvent::Clicked(tag));
                    // Not every server closes a clicked notification itself.
                    close(&connection, id).await;
                }
            }
            Next::Closed(Some(Ok(message))) => {
                let (sender, path) = origin(&message);
                if server.accepts(sender.as_deref(), path.as_deref())
                    && let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>()
                    && let Some(tag) = server.remove_id(id)
                {
                    sink.send(PlatformEvent::Closed(tag));
                }
            }
            Next::Owner(Some(Ok(message))) => {
                let (sender, _) = origin(&message);
                if sender.as_deref().is_some_and(|s| s == DBUS_NAME)
                    && let Ok((name, _old, new)) =
                        message.body().deserialize::<(String, String, String)>()
                    && name == BUS_NAME
                {
                    for tag in server.owner_changed(Some(new.as_str())) {
                        sink.send(PlatformEvent::Closed(tag));
                    }
                }
            }
            Next::Action(None) | Next::Closed(None) | Next::Owner(None) => break,
            Next::Action(Some(Err(_))) | Next::Closed(Some(Err(_))) | Next::Owner(Some(Err(_))) => {
            }
        }
    }
    Ok(())
}

/// The server's capabilities; an error means no server answers (none runs
/// and none can be started).
async fn capabilities(connection: &Connection) -> zbus::Result<Vec<String>> {
    connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "GetCapabilities", &())
        .await?
        .body()
        .deserialize::<Vec<String>>()
}

/// Whether the server interprets body markup. Unknown counts as yes:
/// escaping shows entities as text on a plain server, which is safer than
/// letting a markup server interpret message text.
fn body_markup(capabilities: &zbus::Result<Vec<String>>) -> bool {
    capabilities.as_ref().map_or(true, |caps| caps.iter().any(|c| c == "body-markup"))
}

/// Shows `shown`; the server's id for it and the unique name that answered.
async fn notify(
    connection: &Connection,
    replaces: u32,
    shown: &Shown,
    markup: bool,
) -> zbus::Result<(u32, Option<String>)> {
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
    let reply = connection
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
        .await?;
    let from = reply.header().sender().map(|sender| sender.as_str().to_owned());
    Ok((reply.body().deserialize::<u32>()?, from))
}

async fn close(connection: &Connection, id: u32) {
    let closed = connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "CloseNotification", &(id,))
        .await;
    if let Err(error) = closed {
        app_log::warn(&format!("cannot take back a notification: {error}"));
    }
}
