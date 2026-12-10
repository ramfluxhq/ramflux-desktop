// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The SDK-backed desktop source: the desktop on a real `rfd`.
//!
//! [`SdkHub`] starts one bridge thread (the only tokio runtime in the
//! application) and hands out an [`SdkSource`] per scope: the daemon (entry
//! page) and each unlocked account. Sources implement the core `Source`
//! trait and talk to the bridge over runtime-agnostic channels; the GPUI side
//! never awaits a tokio future.
//!
//! - [`config`]: socket, deadlines and reconnect backoff.
//! - [`bus`]: requests, failures, deadlines, retry keys, the multiplexed
//!   request connection, the event stream and the push subscription.
//! - [`bridge`]: the bridge thread and one task per scope.
//! - [`plan`]: effects to daemon requests, and the reads.
//! - [`translate`]: daemon answers and events to domain events.
//! - [`capabilities`]: what the daemon cannot do yet, with reasons.
//! - [`clock`]: a clock that keeps running while the computer sleeps.
//! - [`diagnostics`]: the redacted diagnostics bundle.
//! - [`directory`]: what the client directories list that requests need.
//! - [`importer`]: what a chosen file is sent as: re-encoded images,
//!   facts and thumbnails, the bounded MP4 header read.
//! - [`pins`]: pinned contexts persisted in the desktop settings file.
//! - [`cursor`]: event-stream cursors persisted in the desktop settings file.
//! - [`local`]: files, launch settings, a started daemon and the app log.
//! - [`source`]: the `Source` implementation.
//! - [`surface`]: agent surfaces: the daemon's snapshots as blocks, and
//!   actions as the protocol's action bytes.

#![forbid(unsafe_code)]
// Production code: no unwrap, expect, panic or `std::sync` locks (see the
// workspace `Cargo.toml`); tests may.
#![cfg_attr(
    not(test),
    deny(clippy::disallowed_types, clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]

pub mod bridge;
pub mod builtin_nodes;
pub mod bus;
pub mod business;
pub mod capabilities;
pub mod clock;
mod completion;
pub mod config;
pub mod cursor;
pub mod diagnostics;
pub mod directory;
pub mod importer;
pub mod local;
pub mod pins;
pub mod plan;
pub mod prx_host;
pub mod renames;
pub mod source;
pub mod surface;
pub mod translate;
pub mod username_center;

pub use config::{DEFAULT_SOCKET, Deadlines, SchemaSupport, SdkConfig};
pub use plan::conversation::fresh_conversation_id;
pub use plan::media::SEND_LIMIT as ATTACHMENT_LIMIT;

/// The product commit the `ramflux-sdk`, `ramflux-protocol` and
/// `ramflux-crypto` dependencies are built from, read from `Cargo.lock` at
/// build time (so it always names the commit compiled in).
pub const PRODUCT_REV: &str = env!("RAMFLUX_PRODUCT_REV");
pub use source::{DaemonStop, PairingCall, SdkHub, SdkSource};
pub use translate::Scope;

// Test seams: only test targets enable `test-support`.
#[cfg(feature = "test-support")]
#[allow(clippy::disallowed_types, clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub mod test_support;
