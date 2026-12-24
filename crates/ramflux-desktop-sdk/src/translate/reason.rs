// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Reasons and failure messages as locale keys, with arguments.
//!
//! A message the desktop writes itself is a locale key (`backend.*`) the UI
//! translates. When it needs values (the members a group send could not
//! reach), the key is followed by one space and a JSON object of string
//! arguments: `backend.failure.group_routes_unresolved {"members":"…"}`. The
//! UI substitutes them into the translated text; anything else is shown as
//! the daemon wrote it.

use serde_json::{Map, Value};

/// Refusal and failure keys the planner and translator use.
pub mod key {
    /// The conversation has no active route (none captured, or its device
    /// is no longer verified).
    pub const NO_ROUTE: &str = "backend.gap.no_route";
    /// The group conversation is not linked to a group.
    pub const NO_GROUP_LINK: &str = "backend.gap.no_group_link";
    /// No verified device (signing key and target) is listed for the person.
    pub const NO_MEMBER_ROUTE: &str = "backend.gap.no_member_route";
    /// The participant has no member device in the group.
    pub const NOT_A_MEMBER_DEVICE: &str = "backend.gap.no_member_device";
    /// The identity commitment of the contact is not listed.
    pub const NO_COMMITMENT: &str = "backend.gap.no_commitment";
    /// This account's own ids are not known yet.
    pub const NO_SELF: &str = "backend.gap.no_self";
    /// A local credential input (the account code a prompt asked for) was
    /// cancelled or refused (`credential_input_refused`).
    pub const CREDENTIAL_INPUT_REFUSED: &str = "backend.failure.credential_input_refused";
    /// A group leave the group's pacing holds back (`rate_limited`): it is
    /// on its way.
    pub const GROUP_LEAVING: &str = "backend.group.leaving";
    /// The object's direction is not known.
    pub const NO_DIRECTION: &str = "backend.gap.no_direction";
    /// An attachment over the desktop's send limit (`limit`, bytes).
    pub const ATTACHMENT_TOO_LARGE: &str = "backend.failure.attachment_too_large";
    /// A file could not be sent: no home node is pinned for the contact
    /// (a contact added by id only); exchanging contact cards pins it.
    pub const MEDIA_NO_HOME: &str = "backend.media.no_home";
    /// The file's access window ended; it can no longer be downloaded.
    pub const MEDIA_EXPIRED: &str = "backend.media.expired";
    /// The sender deleted the file.
    pub const MEDIA_DELETED: &str = "backend.media.deleted";
    /// The transfer was cancelled here.
    pub const MEDIA_CANCELLED: &str = "backend.media.cancelled";
    /// The recipient's app is too old for this file.
    pub const MEDIA_PEER_UPGRADE: &str = "backend.media.peer_upgrade";
    /// The daemon refused the file with another code (`code`).
    pub const MEDIA_REFUSED: &str = "backend.media.refused";
    /// The recipient (`name`) needs a newer app to receive media.
    pub const MEDIA_PEER_UPGRADE_NAMED: &str = "backend.media.peer_upgrade_named";
    /// Too many devices to share the file with (`max_devices`).
    pub const MEDIA_RECIPIENT_LIMIT: &str = "backend.media.recipient_limit";
    /// The file is larger than the node accepts.
    pub const MEDIA_FILE_TOO_LARGE: &str = "backend.media.file_too_large";
    /// The message carries too much to send together.
    pub const MEDIA_MANIFEST_TOO_LARGE: &str = "backend.media.manifest_too_large";
    /// The account's storage on its node is full.
    pub const MEDIA_QUOTA: &str = "backend.media.quota";
    /// This device has no room for the file.
    pub const MEDIA_DISK_FULL: &str = "backend.media.disk_full";
    /// The transfer waits for the connection to come back.
    pub const MEDIA_WAITING: &str = "backend.media.waiting";
    /// Media cannot be used by this account yet.
    pub const MEDIA_NOT_ENABLED: &str = "backend.media.not_enabled";
    /// The downloaded file did not verify.
    pub const MEDIA_INTEGRITY: &str = "backend.media.integrity";
    /// A send failed for another reason.
    pub const MEDIA_SEND_FAILED: &str = "backend.media.send_failed";
    /// A download failed for another reason.
    pub const MEDIA_DOWNLOAD_FAILED: &str = "backend.media.download_failed";
    /// More pictures and videos than one message carries (`limit`).
    pub const MEDIA_TOO_MANY: &str = "backend.media.too_many";
    /// A file chosen for an album is not a picture or a video (`name`).
    pub const MEDIA_NOT_MEDIA: &str = "backend.media.not_media";
    /// A media send left unfinished when the desktop closed could not be
    /// finished.
    pub const MEDIA_RESTART_UNFINISHED: &str = "backend.media.restart_unfinished";
    /// A media send left unfinished when the desktop closed was not deleted
    /// for everyone, and may have reached the chat (it is listed in Files,
    /// with Retry and Remove from this device).
    pub const MEDIA_RESTART_UNDECIDED: &str = "backend.media.restart_undecided";
    /// A media send left unfinished when the desktop closed was stopped,
    /// and may have reached the chat (listed in Files, with Delete for
    /// everyone and Remove from this device).
    pub const MEDIA_RESTART_STOPPED: &str = "backend.media.restart_stopped";
    /// The account's media is open in another Ramflux Desktop process: it
    /// stays shut in this one.
    pub const MEDIA_OPEN_ELSEWHERE: &str = "backend.media.open_elsewhere";
    /// The file could not be read or written (`reason`).
    pub const FILE: &str = "backend.failure.file";
    /// A group send reached no one: `members` could not be resolved.
    pub const GROUP_ROUTES_UNRESOLVED: &str = "backend.failure.group_routes_unresolved";
    /// An edit named a revision the message no longer has (`edit_conflict`).
    pub const MESSAGE_EDIT_CONFLICT: &str = "backend.message.edit_conflict";
    /// A mutation targeted an optimistic send not yet sealed by the daemon.
    pub const MESSAGE_NOT_READY: &str = "backend.message.not_ready";
    /// The node's host is unreachable because Local Network access was not
    /// allowed (macOS privacy).
    pub const LOCAL_NETWORK: &str = "backend.failure.local_network";
    /// A request to `host` on the local network failed without a reason
    /// the daemon passed on; Local Network access may be missing.
    pub const LOCAL_NETWORK_MAYBE: &str = "backend.failure.local_network_maybe";
    /// A restore from a backup was refused because another account on this
    /// device is locked.
    pub const OTHER_ACCOUNT_LOCKED: &str = "backend.backup.other_account_locked";
    /// A multi-step effect stopped (`done` of `total` applied, `reason`).
    pub const PARTIAL: &str = "backend.failure.partial";
    /// A new conversation: the identity directory does not list the
    /// contact (`name`) yet.
    pub const START_NO_IDENTITY: &str = "backend.failure.start_no_identity";
    /// A new conversation: no device of the contact (`name`) has a
    /// delivery target.
    pub const START_NO_TARGET: &str = "backend.failure.start_no_target";
    /// A new conversation: the contact's (`name`) devices have targets but
    /// no verified signing key.
    pub const START_UNVERIFIED_KEY: &str = "backend.failure.start_unverified_key";

    /// The daemon did not send a surface action (`reason`).
    pub const SURFACE_ACTION_REJECTED: &str = "backend.failure.surface_action_rejected";
    pub const SCHEMA_GATE_CLOSED: &str = "backend.failure.schema_gate_closed";
    /// A second app lock change while one is running (the first one answers).
    pub const APP_LOCK_BUSY: &str = "backend.failure.app_lock_busy";
    /// The daemon refused a surface request with a code the desktop does
    /// not know (`code`).
    pub const SURFACE_REFUSED: &str = "backend.surface.refused";
    /// Typed surface refusals (the daemon's `reason_code`), one key each.
    /// The surface had a newer version than the one shown.
    pub const SURFACE_STALE_VERSION: &str = "backend.surface.stale_version";
    /// The surface's content changed after it was shown.
    pub const SURFACE_STALE_HASH: &str = "backend.surface.stale_hash";
    /// Only the surface's author may do it.
    pub const SURFACE_NOT_AUTHOR: &str = "backend.surface.not_author";
    /// The surface is up to date (nothing to request).
    pub const SURFACE_NOT_OUT_OF_SYNC: &str = "backend.surface.not_out_of_sync";
    /// Asked too recently.
    pub const SURFACE_RATE_LIMITED: &str = "backend.surface.rate_limited";
    /// Too large to send.
    pub const SURFACE_TOO_LARGE: &str = "backend.surface.too_large";
    /// The daemon no longer holds the surface.
    pub const SURFACE_NOT_FOUND: &str = "backend.surface.not_found";
    /// The surface is out of sync.
    pub const SURFACE_OUT_OF_SYNC: &str = "backend.surface.out_of_sync";
    /// Another device of the account takes the surface's actions.
    pub const SURFACE_NOT_ACTION_EXECUTOR: &str = "backend.surface.not_action_executor";
    /// The action was used already.
    pub const SURFACE_ALREADY_USED: &str = "backend.surface.already_used";
    /// The surface is closed.
    pub const SURFACE_CLOSED: &str = "backend.surface.closed";
    /// Not permitted on this surface.
    pub const SURFACE_NOT_PERMITTED: &str = "backend.surface.not_permitted";
    /// The daemon could not accept the request.
    pub const SURFACE_INVALID_REQUEST: &str = "backend.surface.invalid_request";

    /// A new group: no verified device (signing key and delivery target)
    /// is listed for the member (`name`), so the group is not created.
    pub const GROUP_MEMBER_ROUTE: &str = "backend.failure.group_member_route";

    /// Contact refusal `unknown_principal`: No one is registered under this id on the home node.
    pub const CONTACT_UNKNOWN_PRINCIPAL: &str = "backend.contact.unknown_principal";
    /// Contact refusal `invalid_card`: This is not a contact card for your home node.
    pub const CONTACT_INVALID_CARD: &str = "backend.contact.invalid_card";
    /// Contact refusal `card_signature_invalid`: The card's signature does not match its identity.
    pub const CONTACT_CARD_SIGNATURE_INVALID: &str = "backend.contact.card_signature_invalid";
    /// Contact refusal `card_expired`: The card has expired.
    pub const CONTACT_CARD_EXPIRED: &str = "backend.contact.card_expired";
    /// Contact refusal `self_contact`: That is this account itself.
    pub const CONTACT_SELF: &str = "backend.contact.self_contact";
    /// Contact refusal `already_contact`: Already a contact.
    pub const CONTACT_ALREADY: &str = "backend.contact.already_contact";
    /// Contact refusal `root_conflict`: The contact's identity changed while it was being confirmed.
    pub const CONTACT_ROOT_CONFLICT: &str = "backend.contact.root_conflict";
    /// Contact refusal `manifest_invalid`: The contact's published identity could not be verified.
    pub const CONTACT_MANIFEST_INVALID: &str = "backend.contact.manifest_invalid";
    /// Contact refusal `principal_id_ambiguous`: Several identities hold this id on the node.
    pub const CONTACT_AMBIGUOUS: &str = "backend.contact.principal_id_ambiguous";
    /// Re-asking a contact refused while their decline cools down (24 h;
    /// CONTACT-02 r2): `name`.
    pub const CONTACT_REQUEST_COOLDOWN: &str = "backend.contact.request_cooldown";
    /// Open-account send refused: recipient only accepts messages from contacts.
    pub const OPEN_REACH_CLOSED: &str = "backend.open.reach_closed";
    /// Open-account send refused neutrally (recipient blocked).
    pub const OPEN_RECIPIENT_BLOCKED: &str = "backend.open.recipient_blocked";
    /// Open-account send refused: recipient policy temporarily unavailable.
    pub const OPEN_POLICY_UNAVAILABLE: &str = "backend.open.policy_unavailable";
    /// Open-account send refused: send-cost verification failed.
    pub const OPEN_SEND_COST: &str = "backend.open.send_cost";
    /// Open-account reach update conflicted with another device's revision.
    pub const OPEN_REACH_CONFLICT: &str = "backend.open.reach_conflict";
    /// Contact request refusal `request_closed`: answered or expired already.
    pub const CONTACT_REQUEST_CLOSED: &str = "backend.contact.request_closed";
    /// Contact request refusal `request_not_found`: no such request.
    pub const CONTACT_REQUEST_NOT_FOUND: &str = "backend.contact.request_not_found";
    /// Contact request refusal `invalid_request_note`: the note is not usable.
    pub const CONTACT_REQUEST_NOTE: &str = "backend.contact.invalid_request_note";
    /// A request decision or setting refused `Unavailable` (untyped): the
    /// daemon is busy (contact request capacity, CONTACT-02 r3) or its node
    /// is unreachable for now. Nothing changed; try again later.
    pub const CONTACT_REQUEST_UNAVAILABLE: &str = "backend.contact.request_unavailable";
    /// The contact requests could not be listed just now (`reason`): the
    /// daemon has them; the next poll tries again.
    pub const CONTACT_REQUESTS_UNREADABLE: &str = "backend.contact.requests_unreadable";
    /// Contact refusal `rate_limited`: Too many lookups.
    pub const CONTACT_RATE_LIMITED: &str = "backend.contact.rate_limited";
    /// Contact refusal `principal_id_taken`: The id is registered to another identity.
    pub const PRINCIPAL_ID_TAKEN: &str = "backend.contact.principal_id_taken";
    /// Contact refusal `device_id_taken`: The device id is registered to another identity.
    pub const DEVICE_ID_TAKEN: &str = "backend.contact.device_id_taken";
    /// A call received more control messages than the daemon keeps receipts
    /// for; they free up only when the call ends (typed
    /// `CallControlReceiptCapacity`, final).
    pub const CALL_CONTROL_CAPACITY: &str = "backend.call.control_capacity";
    /// A group change would pass a signed-state budget (typed
    /// `GroupStateCapacity`); nothing changed.
    pub const GROUP_STATE_CAPACITY: &str = "backend.group.state_capacity";
    /// A group change was refused (`transfer_requires_sync`) because the
    /// group's devices have not all confirmed its latest state; nothing
    /// changed, and asking again in a minute may work.
    pub const GROUP_SYNC_PENDING: &str = "backend.group.sync_pending";
    /// A group change was refused (`transfer_requires_sync`,
    /// `transfer_outcome_pending`) while an ownership transfer is pending;
    /// nothing changed, and the hold ends within minutes.
    pub const GROUP_TRANSFER_PENDING: &str = "backend.group.transfer_pending";
    /// A group control was refused (`transfer_requires_sync`,
    /// `clock_skew_or_expired_control`): it expired or the devices' clocks
    /// differ by more than five minutes.
    pub const GROUP_CLOCK_SKEW: &str = "backend.group.clock_skew";
    /// A group control was refused (`transfer_requires_sync`,
    /// `head_or_removal_floor_mismatch`): it was prepared on a state the
    /// group has moved past, so it needs a fresh handover; waiting does not
    /// help.
    pub const GROUP_HANDOVER_STALE: &str = "backend.group.handover_stale";
    /// A group change was refused (`transfer_requires_sync`) for a reason this
    /// desktop does not know: nothing changed, and no wait is promised.
    pub const GROUP_NOT_READY: &str = "backend.group.not_ready";
    /// The daemon's media session of a call could not be read.
    pub const CALL_MEDIA: &str = "backend.call.media";
    /// Contact refusal `unavailable`: the home node is unreachable or busy
    /// (the daemon's `Unavailable` covers both); try again later.
    pub const CONTACT_UNAVAILABLE: &str = "backend.contact.unavailable";
    /// Contact refusal `root_replacement`: The card names another identity than the lookup (`name`, `previous`, `proposed`).
    pub const CONTACT_ROOT_REPLACEMENT: &str = "backend.contact.root_replacement";
    /// Contact refusal `no_home_node`: The account has no home node profile.
    pub const CONTACT_NO_HOME_NODE: &str = "backend.contact.no_home_node";

    /// Contact refusal `home_insecure_transport`: the home node's address
    /// is plain HTTP on the network, which a card cannot carry.
    pub const CONTACT_HOME_INSECURE: &str = "backend.contact.home_insecure_transport";
    /// Contact refusal `home_profile_stale`: the home-node profile must be
    /// refreshed first.
    pub const CONTACT_HOME_STALE: &str = "backend.contact.home_profile_stale";
    /// A refused card export (`invalid_card` or a code not known yet).
    pub const CONTACT_EXPORT_FAILED: &str = "backend.contact.export_failed";

    /// A creation or recovery step with no ceremony to act on (it ended, or
    /// was never begun): nothing was changed.
    pub const CEREMONY_REFUSED: &str = "backend.failure.ceremony";

    /// A request failed because the key vault refused it: `vault_missing`.
    pub const VAULT_MISSING: &str = "backend.failure.vault_missing";
    /// A request failed because the key vault refused it: `vault_init_pending`.
    pub const VAULT_INIT_PENDING: &str = "backend.failure.vault_init_pending";
    /// A request failed because the key vault refused it: `vault_import_pending`.
    pub const VAULT_IMPORT_PENDING: &str = "backend.failure.vault_import_pending";
    /// A request failed because the key vault refused it: `vault_corrupt`.
    pub const VAULT_CORRUPT: &str = "backend.failure.vault_corrupt";
    /// A request failed because the key vault refused it: `vault_permission`.
    pub const VAULT_PERMISSION: &str = "backend.failure.vault_permission";
    /// A request failed because the key vault refused it: `vault_locked`.
    pub const VAULT_LOCKED: &str = "backend.failure.vault_locked";
    /// A request failed because the key vault refused it: `vault_busy`.
    pub const VAULT_BUSY: &str = "backend.failure.vault_busy";
    /// A request failed because the key vault refused it: `vault_primary_unavailable`.
    pub const VAULT_PRIMARY_UNAVAILABLE: &str = "backend.failure.vault_primary_unavailable";
    /// A request failed because the key vault refused it: `vault_mode_mismatch`.
    pub const VAULT_MODE_MISMATCH: &str = "backend.failure.vault_mode_mismatch";

    /// Every key above (each needs a translation).
    pub const ALL: [&str; 101] = [
        CREDENTIAL_INPUT_REFUSED,
        GROUP_LEAVING,
        VAULT_MISSING,
        VAULT_INIT_PENDING,
        VAULT_IMPORT_PENDING,
        VAULT_CORRUPT,
        VAULT_PERMISSION,
        VAULT_LOCKED,
        VAULT_BUSY,
        VAULT_PRIMARY_UNAVAILABLE,
        VAULT_MODE_MISMATCH,
        CEREMONY_REFUSED,
        NO_ROUTE,
        NO_GROUP_LINK,
        NO_MEMBER_ROUTE,
        NOT_A_MEMBER_DEVICE,
        NO_COMMITMENT,
        NO_SELF,
        NO_DIRECTION,
        ATTACHMENT_TOO_LARGE,
        MEDIA_NO_HOME,
        MEDIA_EXPIRED,
        MEDIA_DELETED,
        MEDIA_CANCELLED,
        MEDIA_PEER_UPGRADE,
        MEDIA_REFUSED,
        MEDIA_PEER_UPGRADE_NAMED,
        MEDIA_RECIPIENT_LIMIT,
        MEDIA_FILE_TOO_LARGE,
        MEDIA_MANIFEST_TOO_LARGE,
        MEDIA_QUOTA,
        MEDIA_DISK_FULL,
        MEDIA_WAITING,
        MEDIA_NOT_ENABLED,
        MEDIA_INTEGRITY,
        MEDIA_SEND_FAILED,
        MEDIA_DOWNLOAD_FAILED,
        MEDIA_TOO_MANY,
        MEDIA_NOT_MEDIA,
        MEDIA_RESTART_UNFINISHED,
        MEDIA_RESTART_UNDECIDED,
        MEDIA_RESTART_STOPPED,
        FILE,
        GROUP_ROUTES_UNRESOLVED,
        MESSAGE_EDIT_CONFLICT,
        MESSAGE_NOT_READY,
        LOCAL_NETWORK,
        LOCAL_NETWORK_MAYBE,
        PARTIAL,
        START_NO_IDENTITY,
        START_NO_TARGET,
        START_UNVERIFIED_KEY,
        SURFACE_ACTION_REJECTED,
        SCHEMA_GATE_CLOSED,
        APP_LOCK_BUSY,
        SURFACE_REFUSED,
        SURFACE_STALE_VERSION,
        SURFACE_STALE_HASH,
        SURFACE_NOT_AUTHOR,
        SURFACE_NOT_OUT_OF_SYNC,
        SURFACE_RATE_LIMITED,
        SURFACE_TOO_LARGE,
        SURFACE_NOT_FOUND,
        SURFACE_OUT_OF_SYNC,
        SURFACE_NOT_ACTION_EXECUTOR,
        SURFACE_ALREADY_USED,
        SURFACE_CLOSED,
        SURFACE_NOT_PERMITTED,
        SURFACE_INVALID_REQUEST,
        GROUP_MEMBER_ROUTE,
        CONTACT_UNKNOWN_PRINCIPAL,
        CONTACT_INVALID_CARD,
        CONTACT_CARD_SIGNATURE_INVALID,
        CONTACT_CARD_EXPIRED,
        CONTACT_SELF,
        CONTACT_ALREADY,
        CONTACT_ROOT_CONFLICT,
        CONTACT_MANIFEST_INVALID,
        CONTACT_AMBIGUOUS,
        CONTACT_REQUEST_COOLDOWN,
        CONTACT_REQUEST_CLOSED,
        CONTACT_REQUEST_NOT_FOUND,
        CONTACT_REQUEST_NOTE,
        CONTACT_REQUEST_UNAVAILABLE,
        CONTACT_REQUESTS_UNREADABLE,
        CONTACT_RATE_LIMITED,
        PRINCIPAL_ID_TAKEN,
        DEVICE_ID_TAKEN,
        CONTACT_UNAVAILABLE,
        CONTACT_ROOT_REPLACEMENT,
        CONTACT_NO_HOME_NODE,
        CONTACT_HOME_INSECURE,
        CONTACT_HOME_STALE,
        CONTACT_EXPORT_FAILED,
        CALL_CONTROL_CAPACITY,
        GROUP_STATE_CAPACITY,
        GROUP_SYNC_PENDING,
        GROUP_TRANSFER_PENDING,
        GROUP_CLOCK_SKEW,
        GROUP_HANDOVER_STALE,
        GROUP_NOT_READY,
    ];
}

/// `key` with `args`, in the form the UI reads.
pub fn keyed(key: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() {
        return key.to_owned();
    }
    let map: Map<String, Value> =
        args.iter().map(|(name, value)| ((*name).to_owned(), Value::from(*value))).collect();
    format!("{key} {}", Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_carry_their_arguments_as_json() {
        assert_eq!(keyed(key::NO_ROUTE, &[]), key::NO_ROUTE);
        let message = keyed(key::PARTIAL, &[("done", "1"), ("total", "2")]);
        let (name, args) = message.split_once(' ').expect("arguments");
        assert_eq!(name, key::PARTIAL);
        let args: Value = serde_json::from_str(args).expect("json");
        assert_eq!(args, serde_json::json!({ "done": "1", "total": "2" }));
    }
}
