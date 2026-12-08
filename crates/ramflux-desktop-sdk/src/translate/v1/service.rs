// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A v1 service event: pin changes and unknown service rows. They share the
//! conversation stream with messages and order by the same key.

use ramflux_desktop_core::{DomainEvent, MomentKind, SystemLevel, SystemPayload};
use ramflux_protocol::message::{EventIdentity, Service, ServiceAction};

use super::{context_of, moment_id, moment_of, unsupported};
use crate::translate::Translator;

pub(super) fn project(
    translator: &mut Translator,
    identity: &EventIdentity,
    service: &Service,
) -> Vec<DomainEvent> {
    let context = context_of(identity);
    let device = identity.author.as_ref().map_or("", |a| a.device_id.as_str());
    let origin = translator.origin(device);
    let kinds: Vec<MomentKind> = match ServiceAction::try_from(service.action) {
        // Legacy group membership/rename rows and identity changes are handled
        // by MLS group events and `contact.identity_changed` respectively.
        Ok(
            ServiceAction::ServiceMemberAdded
            | ServiceAction::ServiceMemberRemoved
            | ServiceAction::ServiceNameChanged
            | ServiceAction::ServiceKeyChanged,
        ) => Vec::new(),
        // A pin added or removed: one neutral row, whatever the target.
        Ok(ServiceAction::ServicePinAdded | ServiceAction::ServicePinRemoved) => {
            let args = serde_json::json!({ "actor": translator.display_of(&origin) });
            vec![MomentKind::System(SystemPayload {
                level: SystemLevel::Info,
                text: format!("backend.service.pin_changed {args}"),
            })]
        }
        Ok(ServiceAction::ServiceUnspecified) | Err(_) => {
            vec![unsupported("unknown_service_action", "unknown_service_action")]
        }
    };
    kinds
        .into_iter()
        .enumerate()
        .filter_map(|(index, kind)| {
            let mut id = moment_id(&context, &identity.id);
            if index > 0 {
                id = ramflux_desktop_core::MomentId::new(format!("{id}#{index}"));
            }
            super::emit::emit(translator, moment_of(identity, id, origin.as_str(), kind))
        })
        .collect()
}
