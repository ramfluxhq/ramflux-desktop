// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Mutation capability boundary: which message commands the bridge carries.
//!
//! Reply, edit, react, and delete (for everyone, or for this device only) go to
//! the daemon's conversation mutations (`conversation.reply`, `conversation.edit`
//! with the revision it expects, `conversation.react`, `conversation.delete`
//! with its scope).

/// A command the message menu can present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mutation {
    Reply,
    Edit,
    React,
    DeleteLocal,
    DeleteEveryone,
}

/// A typed reason a message command cannot be submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unavailable {
    /// The current bridge has no operation for this command.
    #[error("message command is unavailable on this bridge")]
    BridgeContract,
}

impl Mutation {
    /// Checks operation availability. No UI path may accept a draft for a
    /// command the bridge cannot carry and discard it.
    ///
    /// # Errors
    /// Returns [`Unavailable::BridgeContract`] when a command lacks a bridge operation.
    pub fn check(self) -> Result<(), Unavailable> {
        match self {
            Self::Reply | Self::Edit | Self::React | Self::DeleteLocal | Self::DeleteEveryone => {
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_carried_mutations_are_available() {
        for command in [
            Mutation::Reply,
            Mutation::Edit,
            Mutation::React,
            Mutation::DeleteLocal,
            Mutation::DeleteEveryone,
        ] {
            assert_eq!(command.check(), Ok(()), "{command:?}");
        }
    }
}
