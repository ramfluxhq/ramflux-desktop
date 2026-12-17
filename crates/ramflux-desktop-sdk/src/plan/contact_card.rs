// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Contact cards: adding a contact from the card they shared, and
//! exporting this account's own card.
//!
//! A contact card is the daemon's signed record of an identity (principal,
//! root commitment, home node and its key fingerprint, device hints, display
//! name), exchanged out of band as text, a link or a QR code. The desktop
//! never reads or builds one: it passes the text the user pasted or
//! imported to the daemon, which checks the signature, pins the root
//! commitment the card names and resolves the identity through its
//! verification chain, and it shows the exported text as it came.
//!
//! - Importing a card is `contact.add` `{card}` (the desktop's
//!   `contact.card.import`): the daemon verifies the card's root
//!   commitment, signature and expiry, pins the root it names
//!   (`root_source: card`) and answers `{contact}` like an add by id. The
//!   identity directory and the contact list are read again, so the
//!   contact's devices (and with them a route for a first message) show at
//!   once.
//! - When the card names another root than a provisional name lookup
//!   cached, the daemon refuses with
//!   `root_replacement_confirmation_required` and both roots in `details`;
//!   after the user compared them, the same card goes again with
//!   `replace_provisional_root` (the old root, a compare-and-replace guard).
//! - `contact.card.export` `{}`: answers `{card, link}` and, on daemons that
//!   issue compact v4 cards, `qr_card`. Non-empty `qr_card` is preferred for
//!   display and copy; otherwise `card` is used (a JSON object is shown as
//!   its compact JSON text).
//!
//! Both need the account's home-node profile on the daemon: a card is
//! accepted only for the account's own home node.

use ramflux_desktop_core::ContactCard;
use serde_json::{Value, json};

use super::fetch::{Fetch, Paged};
use super::{Plan, refuse_invalid, text};
use crate::bus::BusRequest;

/// The reads after a contact is added: the contact list (the link) and the
/// identity directory (their devices and commitment).
pub(super) fn contact_refresh() -> Vec<Fetch> {
    vec![Fetch::ContactList, Fetch::first(Paged::Identities)]
}

/// Plans `contact.card.import`.
pub(super) fn import(acct: Option<&str>, body: &Value) -> Plan {
    let card = text(body, "card");
    if card.is_empty() {
        return refuse_invalid("no contact card given");
    }
    let mut add = json!({ "card": card });
    let replace = text(body, "replace_provisional_root");
    if !replace.is_empty() {
        add["replace_provisional_root"] = json!(replace);
    }
    Plan::Call {
        request: BusRequest::new(acct, "contact", "contact.add", add),
        refresh: contact_refresh(),
    }
}

/// Plans `contact.card.export`.
pub(super) fn export(acct: Option<&str>) -> Plan {
    Plan::Call {
        request: BusRequest::new(acct, "contact", "contact.card.export", json!({})),
        refresh: Vec::new(),
    }
}

/// Reads the exported card from the daemon's answer.
///
/// Prefers a non-empty `qr_card` (compact `ramflux-card:v4:...`) for display
/// and copy so large offline post-quantum `card` payloads do not flood the UI;
/// falls back to `card` (string or JSON object) when `qr_card` is absent or
/// blank.
pub fn exported_card(answer: &Value) -> Option<ContactCard> {
    let qr_card = answer["qr_card"].as_str().filter(|qr| !qr.trim().is_empty()).map(str::to_owned);
    let text = match qr_card {
        Some(qr) => qr,
        None => match &answer["card"] {
            Value::String(card) if !card.trim().is_empty() => card.clone(),
            card @ Value::Object(_) => serde_json::to_string(card).ok()?,
            _ => return None,
        },
    };
    let link = answer["link"].as_str().filter(|l| !l.trim().is_empty()).map(str::to_owned);
    Some(ContactCard { text, link })
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{ContactCardProblem, MAX_CONTACT_CARD_LEN, check_contact_card};

    use super::*;

    #[test]
    fn exported_cards_prefer_compact_qr_card_over_offline_card() {
        let offline_v3 = format!("ramflux-card:v3:{}", "a".repeat(35 * 1024));
        let compact_link = format!("ramflux://contact/v4/{}", "b".repeat(344));
        let compact_qr = format!("ramflux-card:v4:{}", "c".repeat(344));

        let card = exported_card(&json!({
            "card": offline_v3,
            "link": compact_link,
            "qr_card": compact_qr,
        }));
        assert_eq!(card, Some(ContactCard { text: compact_qr.clone(), link: Some(compact_link) }));

        let without_link = exported_card(&json!({
            "card": offline_v3,
            "qr_card": compact_qr,
        }));
        assert_eq!(without_link, Some(ContactCard { text: compact_qr, link: None }));
    }

    #[test]
    fn exported_cards_fall_back_when_qr_card_is_absent_or_blank() {
        let card = exported_card(&json!({ "card": "rf-card", "link": "ramflux:contact/x" }));
        assert_eq!(
            card,
            Some(ContactCard { text: "rf-card".into(), link: Some("ramflux:contact/x".into()) })
        );
        let blank_qr = exported_card(&json!({
            "card": "rf-card",
            "link": "ramflux:contact/x",
            "qr_card": "   ",
        }));
        assert_eq!(
            blank_qr,
            Some(ContactCard { text: "rf-card".into(), link: Some("ramflux:contact/x".into()) })
        );
        let empty_qr = exported_card(&json!({
            "card": "rf-card",
            "qr_card": "",
        }));
        assert_eq!(empty_qr, Some(ContactCard { text: "rf-card".into(), link: None }));
        let object = exported_card(&json!({ "card": { "v": 1 }, "link": "", "qr_card": null }));
        assert_eq!(object, Some(ContactCard { text: r#"{"v":1}"#.into(), link: None }));
        assert_eq!(exported_card(&json!({ "card": " ", "qr_card": " " })), None);
        assert_eq!(exported_card(&json!({})), None);
    }

    #[test]
    fn check_contact_card_accepts_40k_offline_v3_and_rejects_over_64_kib() {
        assert_eq!(MAX_CONTACT_CARD_LEN, 64 * 1024);
        let offline_v3 = format!("ramflux-card:v3:{}", "a".repeat(40 * 1024));
        assert_eq!(check_contact_card(&offline_v3), Ok(()));
        assert_eq!(check_contact_card(&"a".repeat(64 * 1024)), Ok(()));
        assert_eq!(
            check_contact_card(&"a".repeat(64 * 1024 + 1)),
            Err(ContactCardProblem::TooLong)
        );
    }
}
