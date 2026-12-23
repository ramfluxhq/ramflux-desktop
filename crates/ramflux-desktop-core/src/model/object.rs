// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Transferable objects.

use serde::{Deserialize, Serialize};

use crate::ids::ObjectId;

/// Object transfer direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// Received.
    Inbound,
    /// Sent.
    Outbound,
}

/// A share of a transfer in basis points (0 to 10,000). It is shown as a
/// whole percent, rounded down, so 99.99 % never reads as done.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Fraction(u16);

impl Fraction {
    /// Nothing moved yet.
    pub const ZERO: Self = Self(0);
    /// All of it.
    pub const WHOLE: Self = Self(10_000);

    /// A fraction from basis points, capped at the whole.
    pub const fn from_basis_points(points: u16) -> Self {
        if points > 10_000 { Self::WHOLE } else { Self(points) }
    }

    /// `done` of `total`, rounded down; zero when `total` is zero.
    pub fn of(done: u64, total: u64) -> Self {
        if total == 0 {
            return Self::ZERO;
        }
        let points = u128::from(done.min(total)) * 10_000 / u128::from(total);
        Self(u16::try_from(points).unwrap_or(10_000))
    }

    /// Its basis points.
    pub const fn basis_points(self) -> u16 {
        self.0
    }

    /// The whole percent shown, rounded down.
    pub const fn percent(self) -> u8 {
        // At most 100, so the cast cannot truncate.
        #[allow(clippy::cast_possible_truncation)]
        let percent = (self.0 / 100) as u8;
        percent
    }

    /// The same share of `total` bytes, rounded down.
    pub fn of_bytes(self, total: u64) -> u64 {
        u64::try_from(u128::from(total) * u128::from(self.0) / 10_000).unwrap_or(total)
    }

    /// As a ratio from 0 to 1 (display only).
    pub fn ratio(self) -> f32 {
        f32::from(self.0) / 10_000.0
    }
}

/// Object transfer state (the media transfer states the clients share, for
/// a send and for a download).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    /// Waiting to start (inbound objects wait for a pull).
    Queued,
    /// A send is being staged into the daemon: the share accepted so far.
    Preparing {
        /// The share of the file the daemon accepted.
        fraction: Fraction,
    },
    /// Bytes moving.
    Transferring {
        /// Bytes transferred so far (for a send: the share uploaded, as bytes
        /// of the file).
        transferred: u64,
    },
    /// A download waiting for its turn: at most three run at once for an
    /// account, the others wait (it can be cancelled meanwhile).
    Waiting,
    /// Paused by the user: held at the share it had.
    Paused {
        /// The share moved before the pause.
        fraction: Fraction,
    },
    /// Finished.
    Complete,
    /// Failed.
    Failed {
        /// Failure reason.
        reason: String,
    },
    /// The attachment's own availability window has passed.
    Expired,
    /// The sender removed it for everyone.
    Removed,
    /// It was not shared with this device.
    NotOnThisDevice,
    /// A send the user deleted for everyone while it was unfinished: the
    /// delete is working, or waits for the account to open or the daemon to
    /// come back (it continues by itself).
    Deleting,
    /// A send the user deleted for everyone could not be deleted. With
    /// `undecided`, the daemon cannot tell whether it reached the chat;
    /// otherwise the message id is known and the delete itself failed.
    /// Retry tries again; the user may also remove it from this device.
    NotDeleted {
        /// Whether it may have reached the chat (nothing proves either way).
        undecided: bool,
    },
    /// A send the client had to stop itself (the user did not delete it),
    /// and nothing proves it never reached the chat. It is not sent again
    /// under a new operation; the user may delete it for everyone or remove
    /// it from this device.
    SendStopped,
}

impl TransferState {
    /// Whether the state is final: nothing can be done with the object any
    /// more.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Expired | Self::Removed | Self::NotOnThisDevice)
    }

    /// Whether a transfer is under way (staging, moving or paused): the
    /// states a cancel applies to.
    pub fn is_under_way(&self) -> bool {
        matches!(
            self,
            Self::Preparing { .. }
                | Self::Transferring { .. }
                | Self::Paused { .. }
                | Self::Waiting
        )
    }
}

/// What kind of media a file is, for how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    /// A still image.
    Image,
    /// An animated image (GIF, animated WebP, APNG).
    Animated,
    /// A video.
    Video,
    /// Any other file.
    File,
}

/// A transferable object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    /// Object id.
    pub id: ObjectId,
    /// File name; `None` when the backend did not report one.
    #[serde(default)]
    pub name: Option<String>,
    /// Size in bytes; `None` when the backend did not report it.
    #[serde(default)]
    pub size: Option<u64>,
    /// Direction.
    pub direction: Direction,
    /// Transfer state.
    pub transfer: TransferState,
    /// Local path the object was saved to.
    #[serde(default)]
    pub saved_to: Option<String>,
    /// Short text preview supplied by the source (never fetched by the UI).
    #[serde(default)]
    pub preview: Option<String>,
    /// Media type the sender declared, when known.
    #[serde(default)]
    pub mime: Option<String>,
    /// The desktop's private copy of the bytes, once downloaded (or the
    /// file this device sent). Shown inline when it is an image.
    #[serde(default)]
    pub local_path: Option<String>,
    /// Whether the local copy checked out, by its content, as a video
    /// another app may play (MP4, QuickTime, or WebM); the file name and
    /// declared type play no part.
    #[serde(default)]
    pub playable: bool,
    /// Whether the local copy checked out, by its content and type, as a
    /// safe non-executable file (video, image, PDF, audio, plain text, or
    /// safe non-macro office document) that may be handed to another app.
    #[serde(default)]
    pub safe_open: bool,
}

/// Whether `name` carries a recognized video file extension (used when the
/// declared MIME is absent or generic `application/octet-stream`).
pub fn is_video_filename(name: &str) -> bool {
    let Some((_, ext)) = name.trim().rsplit_once('.') else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v" | "webm" | "mkv" | "3gp")
}

impl Object {
    /// The name to show: the reported file name, else the object id.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.id.to_string())
    }

    /// Whether the declared type is a still image the desktop shows inline.
    pub fn is_image(&self) -> bool {
        self.mime.as_deref().is_some_and(|mime| {
            matches!(
                mime.to_ascii_lowercase().as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp"
            )
        })
    }

    /// Whether the object is a video (by verified content, declared `video/*`
    /// type, or generic MIME with a recognized video filename extension).
    pub fn is_video(&self) -> bool {
        if self.playable {
            return true;
        }
        let mime = self.mime.as_deref().map(str::to_ascii_lowercase);
        if mime.as_deref().is_some_and(|m| m.starts_with("video/")) {
            return true;
        }
        let generic =
            mime.as_deref().is_none_or(|m| m.is_empty() || m == "application/octet-stream");
        generic && self.name.as_deref().is_some_and(is_video_filename)
    }

    /// Whether the object may be handed to another app: complete (inbound or
    /// outbound), backed by a local file, and its bytes checked out as a
    /// playable video or safe non-executable attachment.
    pub fn openable(&self) -> bool {
        matches!(self.transfer, TransferState::Complete)
            && self.local_path.is_some()
            && (self.playable || self.safe_open)
    }
}

impl Object {
    /// Transfer progress from 0 to 1.
    pub fn progress(&self) -> f32 {
        match &self.transfer {
            TransferState::Queued
            | TransferState::Failed { .. }
            | TransferState::Expired
            | TransferState::Removed
            | TransferState::NotOnThisDevice
            | TransferState::Waiting
            | TransferState::Deleting
            | TransferState::NotDeleted { .. }
            | TransferState::SendStopped => 0.0,
            TransferState::Complete => 1.0,
            TransferState::Preparing { fraction } | TransferState::Paused { fraction } => {
                fraction.ratio()
            }
            TransferState::Transferring { transferred } => match self.size {
                Some(size) if size > 0 => Fraction::of(*transferred, size).ratio(),
                _ => 0.0,
            },
        }
    }

    /// The share moved, when it is known: staging, moving with a known size,
    /// or paused.
    pub fn fraction(&self) -> Option<Fraction> {
        match &self.transfer {
            TransferState::Preparing { fraction } | TransferState::Paused { fraction } => {
                Some(*fraction)
            }
            TransferState::Transferring { transferred } => {
                self.size.filter(|size| *size > 0).map(|size| Fraction::of(*transferred, size))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fraction_rounds_down_and_never_passes_the_whole() {
        assert_eq!(Fraction::of(9_999, 10_000).percent(), 99);
        assert_eq!(Fraction::of(1, 3).basis_points(), 3_333);
        assert_eq!(Fraction::of(5, 0), Fraction::ZERO);
        assert_eq!(Fraction::of(12, 10), Fraction::WHOLE);
        assert_eq!(Fraction::from_basis_points(20_000), Fraction::WHOLE);
        assert_eq!(Fraction::from_basis_points(6_000).of_bytes(1_000), 600);
        assert_eq!(Fraction::WHOLE.of_bytes(u64::MAX), u64::MAX);
    }

    #[test]
    fn paused_and_preparing_report_their_share() {
        let mut object = Object {
            id: ObjectId::new("o"),
            name: None,
            size: Some(1_000),
            direction: Direction::Outbound,
            transfer: TransferState::Paused { fraction: Fraction::from_basis_points(6_000) },
            saved_to: None,
            preview: None,
            mime: Some("video/mp4".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        };
        assert_eq!(object.fraction().map(Fraction::percent), Some(60));
        assert!(object.transfer.is_under_way() && object.is_video());
        object.transfer = TransferState::Transferring { transferred: 400 };
        assert_eq!(object.fraction().map(Fraction::percent), Some(40));
        object.transfer = TransferState::Removed;
        assert!(object.transfer.is_final() && object.fraction().is_none());
    }

    #[test]
    fn inbound_and_outbound_complete_checked_videos_open_and_unverified_fail_closed() {
        let mut object = Object {
            id: ObjectId::new("o"),
            name: Some("clip.mp4".to_owned()),
            size: Some(1_000),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("video/mp4".to_owned()),
            local_path: Some("/media/acct/o".to_owned()),
            playable: true,
            safe_open: false,
        };
        assert!(object.openable(), "inbound downloaded playable video opens");
        object.playable = false;
        assert!(!object.openable(), "a declared video whose content did not check out");
        object.playable = true;
        object.direction = Direction::Outbound;
        assert!(object.openable(), "outbound local playable video opens");
        object.playable = false;
        assert!(!object.openable(), "outbound file whose content did not check out stays closed");
        // Safe non-video attachment (e.g. PDF) is openable without being misclassified as video.
        let mut pdf = Object {
            id: ObjectId::new("o-pdf"),
            name: Some("report.pdf".to_owned()),
            size: Some(4_096),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("application/pdf".to_owned()),
            local_path: Some("/media/acct/o-pdf".to_owned()),
            playable: false,
            safe_open: true,
        };
        assert!(pdf.openable(), "safe non-video attachment opens");
        assert!(!pdf.is_video(), "safe non-video attachment is never classified as video");
        pdf.direction = Direction::Outbound;
        assert!(pdf.openable(), "outbound safe non-video attachment opens");
        pdf.safe_open = false;
        assert!(!pdf.openable(), "unsafe or unverified non-video attachment stays closed");
        object.playable = true;
        object.direction = Direction::Inbound;
        object.transfer = TransferState::Transferring { transferred: 10 };
        assert!(!object.openable(), "an incomplete download");
        object.transfer = TransferState::Complete;
        object.local_path = None;
        assert!(!object.openable());

        // Generic MIME with recognized video filename is classified as video,
        // while non-video filename stays non-video.
        let mut generic = Object {
            id: ObjectId::new("o-bin"),
            name: Some("recording.MOV".to_owned()),
            size: Some(2_000),
            direction: Direction::Inbound,
            transfer: TransferState::Queued,
            saved_to: None,
            preview: None,
            mime: Some("application/octet-stream".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        };
        assert!(generic.is_video());
        generic.name = Some("notes.txt".to_owned());
        assert!(!generic.is_video());
    }
}
