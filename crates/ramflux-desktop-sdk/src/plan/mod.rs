// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Effects to daemon requests.
//!
//! Desktop contract methods are close to the daemon's but not identical:
//! names differ (`message.send` is `group.send` for a group), ids differ
//! (a desktop grant id is the daemon's approval id) and bodies differ. Each
//! supported method maps to exactly one request plus the reads that refresh
//! what it changed; unsupported methods are refused with their reason.
//! Every request that changes daemon state gets a fresh retry key here, once
//! per effect (see [`crate::bus::idempotency`]).
//!
//! - [`fetch`]: the reads.
//! - [`identity`]: fresh identity material for account creation.
//! - [`contact`]: contact effects and the links they name, and identity.
//! - [`contact_card`]: adding a contact from a card, exporting this account's.
//! - [`conversation`]: starting a direct conversation (its first message).
//! - [`message`]: direct and group sends.
//! - [`media`]: attachments: send, download, save, retry and cancel.
//! - [`mls_group`]: MLS groups.
//! - [`surface`]: surface actions and update requests.
//! - [`card_session`]: the card runtime's session calls (`card.session.*`).
//! - [`task`]: starting, accepting, declining, cancelling and resolving
//!   conversation tasks.
//! - [`backup`]: full backup and restore jobs.
//! - [`agents`]: named agents: creation, persona, access, jobs and approvals,
//!   and the PRX runtime on this computer (in process, no bus call).
//! - [`call`]: placing, answering, declining and hanging up voice calls.

pub mod agents;
pub mod avatar;
pub mod backup;
pub mod call;
pub mod card_image;
pub mod card_session;
pub mod contact;
pub mod contact_card;
pub mod conversation;
pub mod fetch;
pub mod media;
pub mod message;
pub mod mls_group;
pub mod pairing;
pub mod surface;
pub mod task;
pub mod username;

use ramflux_desktop_core::{
    AccountId, AgentRuntimeAction, ContextId, ContextKind, Effect, FailureCode, MomentId, ObjectId,
    PinSource, SecretInput, methods,
};
use serde_json::{Value, json};

use crate::bus::{BusRequest, idempotency};
use crate::capabilities;
use crate::directory::Directory;
pub use contact::KnownLink;
use fetch::Fetch;

/// What the source learned that a request needs.
pub trait Known {
    /// Kind of a known context.
    fn context_kind(&self, context: &ContextId) -> Option<ContextKind>;
    /// This device's id in the account (the sender and group actor id).
    fn self_device(&self) -> Option<&str>;
    /// The daemon's grant id for an approved desktop grant (approval id).
    fn daemon_grant_id(&self, approval: &str) -> Option<&str>;
    /// This account's principal id (the requester of the links it adds).
    fn self_principal(&self) -> Option<&str> {
        None
    }
    /// The contact link with `participant`, as the daemon last listed it.
    fn contact_link(&self, participant: &str) -> Option<&KnownLink> {
        let _ = participant;
        None
    }
    /// What the client directories listed (routes, devices, commitments).
    fn directory(&self) -> Option<&Directory> {
        None
    }
    /// Where a reported surface lives, by its desktop id (`surface_ref`).
    fn surface(&self, surface_ref: &str) -> Option<&crate::surface::SurfaceTarget> {
        let _ = surface_ref;
        None
    }
    /// The name this account keeps for a conversation (a rename on its way
    /// first), which group calls carry.
    fn kept_title(&self, context: &ContextId) -> Option<&str> {
        self.directory().and_then(|d| d.title_of(context))
    }
    /// Where a reported task lives, by its desktop id.
    fn task(&self, task_id: &str) -> Option<&task::TaskTarget> {
        let _ = task_id;
        None
    }
    /// What a reply, edit, reaction or delete of a listed message names.
    fn message_target(&self, moment: &MomentId) -> Option<&message::MessageTarget> {
        let _ = moment;
        None
    }
    /// Whether `context` is a direct conversation this session started that
    /// `conversation.directory` may not have listed yet.
    fn is_started_context(&self, context: &ContextId) -> bool {
        let _ = context;
        false
    }
    /// Whether `moment` is a locally tracked failed outgoing text moment that
    /// has no daemon journal target yet.
    fn is_local_failed_moment(&self, moment: &MomentId) -> bool {
        let _ = moment;
        false
    }
    /// The delete for everyone that started a PRX history erase of
    /// `context`, as it was sent.
    fn erase_request(&self, context: &ContextId) -> Option<&message::EraseRequest> {
        let _ = context;
        None
    }
    /// What is known about an attachment.
    fn media(&self, object: &ObjectId) -> Option<&media::MediaRef> {
        let _ = object;
        None
    }
    /// The private copy of a downloaded (or sent) attachment.
    fn media_file(&self, object: &ObjectId) -> Option<&std::path::Path> {
        let _ = object;
        None
    }
    /// The declared filename and MIME type of an attachment, if known.
    fn media_meta(&self, object: &ObjectId) -> Option<(Option<&str>, Option<&str>)> {
        let _ = object;
        None
    }
    /// The account's private media folder (for hand-over links).
    fn media_folder(&self) -> Option<&std::path::Path> {
        None
    }
    /// The `contact` identifier the SDK knows `participant` by (named in its
    /// last change event or refused send, else the identity commitment).
    fn identity_contact(&self, participant: &str) -> Option<String> {
        self.directory()?.identities.get(participant)?.commitment.clone()
    }
    /// The transfer state of an attachment, as last reported.
    fn transfer_state(&self, object: &ObjectId) -> Option<&ramflux_desktop_core::TransferState> {
        let _ = object;
        None
    }
}

/// How to perform one effect.
#[derive(Debug)]
pub enum Plan {
    /// One request, then the reads that refresh what it changed.
    Call {
        /// The request.
        request: BusRequest,
        /// Reads after success.
        refresh: Vec<Fetch>,
    },
    /// Requests in order (one per member device); the first failure stops
    /// the rest and is reported with how many were applied.
    Calls {
        /// The requests.
        requests: Vec<BusRequest>,
        /// Reads after the last one, or after a failure.
        refresh: Vec<Fetch>,
    },
    /// An attachment job, run step by step (see [`media`]).
    Media(media::Job),
    /// The read of an image slot's bytes through the object API (see
    /// [`card_image`]).
    CardImage(Box<card_image::Job>),
    /// Normalizes a local image to a square PNG (`<= 40 KiB`), stages it via
    /// `attachment.prepare.*` (`kind: "group"`), and calls `group.avatar.set`.
    GroupAvatarSet(Box<mls_group::GroupAvatarJob>),
    /// A desktop-local preference; the translator echoes it.
    Local,
    /// A username claim or change, run as a job (see [`username`]).
    Username(Box<username::ClaimJob>),
    /// Write the redacted diagnostics bundle to `path`.
    Diagnostics {
        /// Destination chosen by the user.
        path: String,
    },
    /// Run a PRX runtime action on this computer, in process. The provider
    /// key is handed only to PRX's key callback.
    PrxHost {
        /// The action.
        action: AgentRuntimeAction,
        /// The provider (install only).
        provider: String,
        /// The model (install only).
        model: String,
        /// The provider key (install only).
        key: Option<SecretInput>,
        /// The `prx` file the owner confirmed (install only).
        confirmed_path: Option<String>,
    },
    /// The effect cannot be performed.
    Refuse {
        /// Classification.
        code: FailureCode,
        /// Message or reason key.
        message: String,
    },
}

/// One planned effect.
#[derive(Debug)]
pub struct Planned {
    /// Contract method.
    pub method: String,
    /// The effect's (secret-free) body.
    pub body: Value,
    /// How to perform it.
    pub plan: Plan,
}

/// Plans `effect` for the scope's `account` (`None` for the daemon scope).
pub fn plan(account: Option<&AccountId>, effect: Effect, known: &impl Known) -> Planned {
    if let Effect::AgentRuntime { action, provider, model, key, nonce, confirmed_path } = effect {
        return Planned {
            method: agents::RUNTIME_METHOD.to_owned(),
            body: json!({
                "action": agents::runtime_action_name(action),
                "provider": provider,
                "nonce": nonce,
            }),
            plan: Plan::PrxHost { action, provider, model, key, confirmed_path },
        };
    }
    let (method, body, secrets) = match effect {
        Effect::Call { method, body } => (method, body, Vec::new()),
        Effect::SecretCall { method, body, secrets } => (method, body, secrets),
        Effect::RequireConfirmation { .. } | Effect::AgentRuntime { .. } => {
            return Planned {
                method: String::new(),
                body: Value::Null,
                plan: refuse_invalid("a confirmation request is not an effect"),
            };
        }
    };
    let plan = if let Some(reason) = capabilities::reason_for(&method) {
        Plan::Refuse { code: FailureCode::UnsupportedByBackend, message: reason.to_owned() }
    } else {
        keyed(map(account, &method, &body, secrets, known))
    };
    // The link/invite of a join is a secret: the planned copy of the body never keeps it.
    let mut body = body;
    if method == methods::MLS_GROUP_JOIN
        && let Some(link) = body.get_mut("link")
    {
        *link = Value::from("<redacted>");
    }
    if method == methods::AGENT_GROUP_JOIN
        && let Some(invite) = body.get_mut("invite")
    {
        *invite = Value::from("<redacted>");
    }
    Planned { method, body, plan }
}

/// Gives a mutating request its retry key.
fn keyed(plan: Plan) -> Plan {
    let key = |request: BusRequest| -> Result<BusRequest, String> {
        // A request sent again (a Retry) keeps the key it was first sent with.
        if request.operation_id.is_none() && idempotency::is_mutation(&request.method) {
            Ok(request.with_operation_id(idempotency::fresh_key()?))
        } else {
            Ok(request)
        }
    };
    match plan {
        Plan::Call { request, refresh } => match key(request) {
            Ok(request) => Plan::Call { request, refresh },
            Err(message) => refuse_invalid(&message),
        },
        Plan::Calls { requests, refresh } => {
            match requests.into_iter().map(key).collect::<Result<Vec<_>, _>>() {
                Ok(requests) => Plan::Calls { requests, refresh },
                Err(message) => refuse_invalid(&message),
            }
        }
        other => other,
    }
}

/// Refuses with a reason key (translated by the UI).
pub(crate) fn refuse(reason: &str) -> Plan {
    Plan::Refuse { code: FailureCode::UnsupportedByBackend, message: reason.to_owned() }
}

/// The conversation actions an MLS group does not take in this build: the
/// group interface has no reply, edit, delete, mute or disappearing setting
/// yet (GROUP-MLS-UI). Attachments are gated by kind in the capability table.
const GROUP_MLS_GAPS: [&str; 6] = [
    methods::MESSAGE_REPLY,
    methods::MESSAGE_EDIT,
    methods::MESSAGE_REACT,
    methods::MESSAGE_DELETE,
    methods::CONTEXT_MUTE,
    methods::CONTEXT_DISAPPEARING,
];

/// Whether `method` names a group conversation that cannot take it yet.
fn group_mls_gap(method: &str, body: &Value, known: &impl Known) -> bool {
    GROUP_MLS_GAPS.contains(&method)
        && known.context_kind(&ContextId::new(text(body, "context_id"))) == Some(ContextKind::Group)
}

pub(crate) fn refuse_invalid(message: &str) -> Plan {
    Plan::Refuse { code: FailureCode::Daemon("invalid".to_owned()), message: message.to_owned() }
}

pub(crate) fn text<'a>(body: &'a Value, field: &str) -> &'a str {
    body.get(field).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn call(request: BusRequest) -> Plan {
    Plan::Call { request, refresh: Vec::new() }
}

fn map(
    account: Option<&AccountId>,
    method: &str,
    body: &Value,
    mut secrets: Vec<SecretInput>,
    known: &impl Known,
) -> Plan {
    let acct = account.map(AccountId::as_str);
    let node = || json!({ "node_id": text(body, "node_id") });
    if group_mls_gap(method, body, known) {
        return refuse(capabilities::reason::GROUP_MLS);
    }
    match method {
        methods::NODE_ADD => {
            call(BusRequest::new(None, "node", "node.add", json!({ "url": text(body, "url") })))
        }
        methods::NODE_CONFIRM => {
            let pin = serde_json::from_value::<PinSource>(body["pin_source"].clone()).ok();
            let pin = match pin {
                Some(PinSource::Manual) => "tofu",
                Some(PinSource::Invite) => "invitation",
                Some(PinSource::Bootstrap) => "builtin",
                Some(PinSource::Operator) => "operator",
                None => return refuse_invalid("unknown pin source"),
            };
            let mut request = json!({ "node_id": text(body, "node_id"), "pin_source": pin });
            if pin == "tofu" || pin == "operator" {
                // First use pins the key the user was shown; an operator pin
                // the key the operator gave: either is sent back as the
                // expected key, so a different one is refused.
                let key = text(body, if pin == "tofu" { "public_key" } else { "operator_key" });
                if key.is_empty() {
                    return refuse_invalid("no node key to trust");
                }
                request["expected_public_key"] = json!(key);
            }
            call(BusRequest::new(None, "node", "node.confirm", request))
        }
        methods::NODE_PROBE => call(BusRequest::new(None, "node", "node.probe", node())),
        methods::NODE_REMOVE => call(BusRequest::new(None, "node", "node.remove", node())),
        methods::NODE_SET_DEFAULT => {
            call(BusRequest::new(None, "node", "node.set_default", node()))
        }
        methods::NODE_SET_ENABLED => {
            let request = json!({ "node_id": text(body, "node_id"), "enabled": body["enabled"] });
            call(BusRequest::new(None, "node", "node.set_enabled", request))
        }
        methods::ACCOUNT_UNLOCK => match secrets.pop() {
            // Always sent with its passphrase: a passphrase-less unlock would
            // let the daemon prompt on this connection's attended provider.
            // The app lock's state is read back with the unlock.
            Some(secret) => Plan::Call {
                request: BusRequest::new(
                    Some(text(body, "account_id")),
                    "account",
                    "account.unlock",
                    json!({}),
                )
                .with_secret("passphrase", secret),
                refresh: vec![Fetch::AppLock(AccountId::new(text(body, "account_id")))],
            },
            None => refuse_invalid("missing passphrase"),
        },
        methods::ACCOUNT_LOCK => call(BusRequest::new(
            Some(text(body, "account_id")),
            "account",
            "account.lock",
            json!({}),
        )),
        // The account id is in the header; the confirmation (the same id) is
        // a secret body field, spliced in only when the frame is written.
        methods::ACCOUNT_REMOVE_LOCAL => call(
            BusRequest::new(
                Some(text(body, "account_id")),
                "account",
                "account.remove_local",
                json!({}),
            )
            .with_json("confirmation", json!(text(body, "account_id"))),
        ),
        methods::DEVICE_UNLINK_SELF => call(
            BusRequest::new(
                Some(text(body, "account_id")),
                "device",
                "device.unlink_self",
                json!({
                    "allow_offline_force_local": body["allow_offline_force_local"]
                        .as_bool()
                        .unwrap_or(false),
                }),
            )
            .with_json("confirmation", json!(text(body, "account_id"))),
        ),
        methods::APP_LOCK_CONFIGURE => call(BusRequest::new(
            Some(text(body, "account_id")),
            "account",
            "account.app_lock.configure",
            json!({ "enabled": body["enabled"], "timeout_ms": body["timeout_ms"] }),
        )),
        methods::APP_LOCK_LOCK => call(BusRequest::new(
            Some(text(body, "account_id")),
            "account",
            "account.app_lock.lock",
            json!({}),
        )),
        methods::APP_LOCK_LIFECYCLE => call(BusRequest::new(
            Some(text(body, "account_id")),
            "account",
            "account.app_lock.lifecycle",
            json!({ "state": body["state"] }),
        )),
        methods::ACCOUNT_ROTATE_PASSPHRASE => {
            let mut secrets = secrets.into_iter();
            match (secrets.next(), secrets.next()) {
                (Some(current), Some(next)) => call(
                    BusRequest::new(
                        Some(text(body, "account_id")),
                        "account",
                        "account.passphrase.rotate",
                        json!({}),
                    )
                    .with_secret("old_passphrase", current)
                    .with_secret("new_passphrase", next),
                ),
                _ => refuse_invalid("missing passphrases"),
            }
        }
        methods::BACKUP_CREATE
        | methods::RESTORE_VERIFY
        | methods::RESTORE_INSTALL
        | methods::BACKUP_CANCEL => backup::backup_effect(acct, method, body, secrets),
        methods::AURA_HOST_MANAGE => agents::aura_effect(body, account),
        _ if agents::is_agent_method(method) => agents::agent_effect(method, body, account),
        methods::DIAGNOSTICS_EXPORT => Plan::Diagnostics { path: text(body, "path").to_owned() },
        _ if acct.is_none() => refuse_invalid("this action needs an unlocked account"),
        methods::USERNAME_CLAIM => username::claim(acct, body, std::mem::take(&mut secrets)),
        methods::CARD_APPROVAL_FINISH => {
            match card_session::approval_finish(acct, body, std::mem::take(&mut secrets)) {
                Some(plan) => plan,
                None => refuse_invalid("the card approval does not follow the contract"),
            }
        }
        methods::CARD_IMAGE_LOAD => match card_image::job(acct, body) {
            Some(job) => Plan::CardImage(Box::new(job)),
            None => refuse_invalid("the image read does not follow the contract"),
        },
        method if card_session::is_card_method(method) => {
            match card_session::request(acct, method, body, std::mem::take(&mut secrets)) {
                Some(request) => Plan::Call { request, refresh: Vec::new() },
                None => refuse_invalid("the card call does not follow the contract"),
            }
        }
        _ => account_call(acct, method, body, known),
    }
}

fn account_call(acct: Option<&str>, method: &str, body: &Value, known: &impl Known) -> Plan {
    let context = text(body, "context_id");
    match method {
        methods::GRANT_APPROVE | methods::GRANT_DENY => {
            let daemon =
                if method == methods::GRANT_APPROVE { "grant.approve" } else { "grant.deny" };
            let request = json!({ "approval_id": text(body, "grant_id") });
            Plan::Call {
                request: BusRequest::new(acct, "grant", daemon, request),
                refresh: vec![Fetch::Grants],
            }
        }
        methods::GRANT_REVOKE => {
            let approval = text(body, "grant_id");
            let grant = known.daemon_grant_id(approval).unwrap_or(approval);
            call(BusRequest::new(acct, "grant", "grant.revoke", json!({ "grant_id": grant })))
        }
        methods::STANDING_REVOKE => Plan::Call {
            request: BusRequest::new(
                acct,
                "grant",
                "grant.revoke_standing_approval",
                json!({ "standing_approval_id": text(body, "approval_id") }),
            ),
            refresh: vec![Fetch::StandingApprovals],
        },
        methods::CONTEXT_PIN | methods::CONTEXT_UNPIN => {
            let pinned = method == methods::CONTEXT_PIN;
            if let Some(group_id) =
                ramflux_desktop_core::mls_group::group_of(&ContextId::new(context))
            {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "group",
                        "group.pin",
                        json!({ "group_id": group_id, "pinned": pinned }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Groups)],
                }
            } else {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.pin",
                        json!({ "conversation_id": context, "pinned": pinned }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            }
        }
        methods::CONVERSATION_NOTEPAD_GET => Plan::Call {
            request: BusRequest::new(acct, "conversation", "conversation.notepad.get", json!({})),
            refresh: vec![Fetch::first(fetch::Paged::Conversations)],
        },
        methods::CONVERSATION_SAVE_TO_NOTEPAD => {
            let source_cid = text(body, "source_conversation_id");
            let source_label = text(body, "source_label").trim();
            let group_id = text(body, "group_id");
            let post_id = text(body, "post_id");
            if !group_id.is_empty() && !post_id.is_empty() {
                let mut payload = json!({
                    "source_conversation_id": source_cid,
                    "group_id": group_id,
                    "post_id": post_id,
                });
                if !source_label.is_empty() {
                    payload["source_label"] = json!(source_label);
                }
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.save_to_notepad",
                        payload,
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            } else {
                let raw_wire_id = text(body, "source_message_id");
                let wire_id = if !raw_wire_id.is_empty() {
                    raw_wire_id.to_owned()
                } else {
                    let moment = MomentId::new(text(body, "moment_id"));
                    let Some(target) = known.message_target(&moment) else {
                        return refuse(crate::translate::reason::key::MESSAGE_NOT_READY);
                    };
                    target.daemon_id.clone()
                };
                if source_cid.is_empty() || wire_id.is_empty() {
                    return refuse_invalid("missing source conversation or message id");
                }
                let mut payload = json!({
                    "source_conversation_id": source_cid,
                    "source_message_id": wire_id,
                });
                if !source_label.is_empty() {
                    payload["source_label"] = json!(source_label);
                }
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.save_to_notepad",
                        payload,
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            }
        }
        methods::CONTEXT_MUTE => {
            let muted = body["muted"].as_bool().unwrap_or(false);
            call(BusRequest::new(
                acct,
                "conversation",
                "conversation.mute",
                json!({ "conversation_id": context, "unmute": !muted }),
            ))
        }
        methods::CONTEXT_ARCHIVE => {
            let archived = body["archived"].as_bool().unwrap_or(false);
            if let Some(group_id) =
                ramflux_desktop_core::mls_group::group_of(&ContextId::new(context))
            {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "group",
                        "group.archive",
                        json!({ "group_id": group_id, "archived": archived }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Groups)],
                }
            } else {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.archive",
                        json!({ "conversation_id": context, "archived": archived }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            }
        }
        methods::CONTEXT_HIDE => {
            let hidden = body["hidden"].as_bool().unwrap_or(false);
            if let Some(group_id) =
                ramflux_desktop_core::mls_group::group_of(&ContextId::new(context))
            {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "group",
                        "group.hide",
                        json!({ "group_id": group_id, "hidden": hidden }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Groups)],
                }
            } else {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.hide",
                        json!({ "conversation_id": context, "hidden": hidden }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            }
        }
        methods::CONTEXT_PURGE => {
            if let Some(group_id) =
                ramflux_desktop_core::mls_group::group_of(&ContextId::new(context))
            {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "group",
                        "group.purge",
                        json!({ "group_id": group_id }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Groups)],
                }
            } else {
                Plan::Call {
                    request: BusRequest::new(
                        acct,
                        "conversation",
                        "conversation.purge",
                        json!({ "conversation_id": context }),
                    ),
                    refresh: vec![Fetch::first(fetch::Paged::Conversations)],
                }
            }
        }
        methods::CONTEXT_DISAPPEARING => call(BusRequest::new(
            acct,
            "conversation",
            "conversation.disappearing.set",
            json!({ "conversation_id": context, "ttl_secs": body["seconds"].as_u64().unwrap_or(0) }),
        )),
        methods::DEVICE_REVOKE => Plan::Call {
            request: BusRequest::new(
                acct,
                "device",
                "device.revoke",
                json!({ "device_id": text(body, "device_id") }),
            ),
            refresh: vec![Fetch::DeviceList],
        },
        methods::DEVICE_RENAME => Plan::Call {
            request: BusRequest::new(
                acct,
                "device",
                "device.rename",
                json!({ "device_id": text(body, "device_id"), "label": text(body, "label") }),
            ),
            refresh: vec![Fetch::DeviceList],
        },
        methods::SEND_MESSAGE => message::send(acct, body, known),
        methods::MESSAGE_REPLY
        | methods::MESSAGE_EDIT
        | methods::MESSAGE_REACT
        | methods::MESSAGE_DELETE => message::mutate(acct, method, body, known),
        methods::MESSAGE_VOICE_PLAYED => {
            let ctx = ContextId::new(text(body, "context_id"));
            if known.context_kind(&ctx).is_none() {
                return refuse_invalid("unknown conversation");
            }
            let moment = MomentId::new(text(body, "moment_id"));
            let wire_id = known.message_target(&moment).map_or_else(
                || {
                    let prefix = format!("msg:{}:", ctx.as_str());
                    moment.as_str().strip_prefix(&prefix).unwrap_or(moment.as_str()).to_owned()
                },
                |t| t.daemon_id.clone(),
            );
            if wire_id.is_empty() {
                return refuse_invalid("missing message_id");
            }
            call(BusRequest::new(
                acct,
                "message",
                "message.voice_played",
                json!({
                    "conversation_id": ctx.as_str(),
                    "message_id": wire_id,
                }),
            ))
        }
        methods::GROUP_VOICE_PLAYED => {
            let group_id = text(body, "group_id");
            let post_id = text(body, "post_id");
            if group_id.is_empty() || post_id.is_empty() {
                return refuse_invalid("missing group_id or post_id");
            }
            call(BusRequest::new(
                acct,
                "group",
                "group.voice_played",
                json!({
                    "group_id": group_id,
                    "post_id": post_id,
                }),
            ))
        }
        methods::VOICE_TRANSCRIPT_TOGGLE => Plan::Local,
        methods::CONVERSATION_TRANSCRIBE_VOICE => {
            let ctx = ContextId::new(text(body, "context_id"));
            let ui_locale = {
                let raw = text(body, "ui_locale");
                if raw.is_empty() { "en" } else { raw }
            };
            let force = body["force"].as_bool().unwrap_or(false);
            let group_id = {
                let explicit = text(body, "group_id");
                if explicit.is_empty() {
                    ramflux_desktop_core::mls_group::group_of(&ctx).unwrap_or_default()
                } else {
                    explicit
                }
            };
            if !group_id.is_empty() {
                let post_id = {
                    let p = text(body, "post_id");
                    if p.is_empty() { text(body, "message_id") } else { p }
                };
                if post_id.is_empty() {
                    return refuse_invalid("missing post_id");
                }
                let mls_obj =
                    ramflux_desktop_core::mls_group::attachment_object_id(group_id, post_id, 0);
                let mut req_body = json!({
                    "conversation_id": format!("mls:{group_id}"),
                    "group_id": group_id,
                    "message_id": post_id,
                    "post_id": post_id,
                    "language_hint": "auto",
                    "ui_locale": ui_locale,
                    "force": force,
                });
                if let Some(local_path) =
                    known.media_file(&mls_obj).and_then(canonical_local_audio_path)
                {
                    req_body["local_audio_path"] = json!(local_path);
                }
                call(BusRequest::new(
                    acct,
                    "conversation",
                    "conversation.transcribe_voice",
                    req_body,
                ))
            } else {
                if known.context_kind(&ctx).is_none() && !ramflux_desktop_core::is_notepad_id(&ctx)
                {
                    return refuse_invalid("unknown conversation");
                }
                let moment = MomentId::new(text(body, "moment_id"));
                let prefix = format!("msg:{}:", ctx.as_str());
                let explicit_mid = text(body, "message_id");
                let wire_id = if !explicit_mid.is_empty() {
                    let stripped = explicit_mid.strip_prefix(&prefix).unwrap_or(explicit_mid);
                    known
                        .message_target(&MomentId::new(format!("{prefix}{stripped}")))
                        .map_or_else(|| stripped.to_owned(), |t| t.daemon_id.clone())
                } else {
                    known.message_target(&moment).map_or_else(
                        || {
                            moment
                                .as_str()
                                .strip_prefix(&prefix)
                                .unwrap_or(moment.as_str())
                                .to_owned()
                        },
                        |t| t.daemon_id.clone(),
                    )
                };
                if wire_id.is_empty() {
                    return refuse_invalid("missing message_id");
                }
                let local_suffix = moment
                    .as_str()
                    .strip_prefix(&prefix)
                    .filter(|s| !s.is_empty() && *s != wire_id);
                let local_audio = known
                    .media_file(&media::object_id(&wire_id, 0))
                    .or_else(|| {
                        local_suffix
                            .and_then(|local_id| known.media_file(&media::object_id(local_id, 0)))
                    })
                    .and_then(canonical_local_audio_path);
                let mut req_body = json!({
                    "conversation_id": ctx.as_str(),
                    "message_id": wire_id,
                    "language_hint": "auto",
                    "ui_locale": ui_locale,
                    "force": force,
                });
                if let Some(local_path) = local_audio {
                    req_body["local_audio_path"] = json!(local_path);
                }
                call(BusRequest::new(
                    acct,
                    "conversation",
                    "conversation.transcribe_voice",
                    req_body,
                ))
            }
        }
        methods::PRX_HISTORY_ERASE_RETRY => message::erase_retry(body, known),
        methods::USERNAME_CONTACT_ADD => contact::username_add(acct, body),
        methods::USERNAME_RESOLVE => username::resolve(acct, body),
        methods::ACCOUNT_REACH_SET => username::reach_set(acct, body),
        methods::CONVERSATION_OPEN_START => username::open_start(acct, body),
        methods::CONTACT_REQUESTS_REPLY => username::request_reply(acct, body),
        methods::CONVERSATION_START => conversation::start(acct, body, known),
        methods::ATTACH_OBJECT => media::send(body, known),
        methods::OBJECT_PULL
        | methods::OBJECT_SAVE
        | methods::OBJECT_RETRY
        | methods::OBJECT_CANCEL
        | methods::OBJECT_PAUSE
        | methods::OBJECT_REMOVE_LOCAL
        | methods::OBJECT_OPEN => media::object_call(method, body, known),
        methods::IDENTITY_STATUS => contact::identity_status(acct, body, known),
        methods::IDENTITY_ACCEPT_CHANGE => contact::accept_change(acct, body, known),
        methods::CONVERSATION_SECURITY => conversation::security(acct, body),
        methods::SURFACE_REQUEST_RESYNC => surface::request_resync(acct, body, known),
        methods::CONTACT_CARD_IMPORT => contact_card::import(acct, body),
        methods::CONTACT_CARD_EXPORT => contact_card::export(acct),
        methods::CALL_INVITE
        | methods::CALL_ANSWER
        | methods::CALL_REJECT
        | methods::CALL_HANGUP
        | methods::CALL_SET_VIDEO
        | methods::CALL_SET_TRANSLATION
        | methods::CALL_SETTINGS_SET => call::call_effect(acct, method, body),
        methods::PROFILE_AVATAR_GET
        | methods::PROFILE_AVATAR_SET
        | methods::PROFILE_AVATAR_REMOVE
        | methods::CONTACT_AVATAR_GET => {
            let mut planned = avatar::avatar_effect(acct, method, body);
            if method == methods::PROFILE_AVATAR_SET
                && let Plan::Call { ref mut refresh, .. } = planned
            {
                refresh.push(Fetch::OwnAvatar);
            }
            planned
        }
        methods::TASK_START | methods::TASK_CANCEL | methods::TASK_RESOLVE => {
            task::task_call(acct, method, body, known)
        }
        methods::CONTACT_REQUEST_ACCEPT
        | methods::CONTACT_REQUEST_DECLINE
        | methods::CONTACT_REQUEST_BLOCK
        | methods::CONTACT_REQUESTS_POLICY => contact::request_call(acct, method, body),
        methods::CONTACT_ADD
        | methods::CONTACT_ACCEPT
        | methods::CONTACT_REJECT
        | methods::CONTACT_BLOCK
        | methods::CONTACT_UNBLOCK
        | methods::CONTACT_REMOVE => contact::contact_call(acct, method, body, known),
        // W: the pin batch enables these on a live source (see the bridge).
        method if methods::is_mls_group(method) => mls_group::plan(acct, method, body),
        _ => refuse_invalid("no daemon counterpart"),
    }
}

fn canonical_local_audio_path(path: &std::path::Path) -> Option<String> {
    let resolved = std::fs::canonicalize(path).ok()?;
    if !resolved.is_absolute() || !resolved.is_file() {
        return None;
    }
    let raw = resolved.to_str()?;
    if raw.is_empty()
        || raw.len() > 4096
        || raw.chars().any(char::is_control)
        || raw.starts_with("//")
        || raw.split(['/', '\\']).any(|seg| matches!(seg, "." | ".."))
    {
        return None;
    }
    Some(raw.to_owned())
}
