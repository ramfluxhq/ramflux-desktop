// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The built-in node list: one checked-in data file
//! (`data/builtin-nodes.json`, the same shape on every client) naming the
//! nodes a new user is offered before typing an address. Each entry gives
//! the node's address, its operator pin (the node key the operator
//! published, base64url) and a label. The desktop looks the address up like
//! a typed one (`node.add`) and offers the operator pin for the confirm
//! (`node.confirm` with pin source `operator`), so the node is trusted only
//! when its key is the published one. This is an onboarding preset, not
//! the SDK's `builtin_nodes` (which take full node profiles).

use serde::Deserialize;

/// The checked-in list.
const DATA: &str = include_str!("../data/builtin-nodes.json");

/// One built-in node.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuiltinNode {
    /// The node's discovery address (`https://host:port`).
    pub address: String,
    /// The node key the operator published (base64url).
    pub operator_pin: String,
    /// What the node is called in the list.
    pub label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    nodes: Vec<BuiltinNode>,
}

/// The built-in nodes, in file order. A file this build cannot read (another
/// version, a malformed entry) offers none.
#[must_use]
pub fn builtin_nodes() -> Vec<BuiltinNode> {
    match serde_json::from_str::<File>(DATA) {
        Ok(file) if file.version == 1 => file
            .nodes
            .into_iter()
            .filter(|n| n.address.starts_with("https://") && !n.operator_pin.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checked_in_list_names_the_official_node_with_its_operator_pin() {
        let nodes = builtin_nodes();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].address, "https://node.ramflux.org");
        assert_eq!(nodes[0].operator_pin, "x_AtpDTRzkXMiGpcy7qdUQzFf_A1hDdSaatA4HTBwlc");
        assert_eq!(nodes[0].label, "Ramflux official node");
        let key = ramflux_protocol::decode_base64url(&nodes[0].operator_pin).expect("base64url");
        assert_eq!(key.len(), 32, "an Ed25519 node key");
    }
}
