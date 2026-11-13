//! What the engine reports to its user (UI through FFI, or `synk-cli`).
//!
//! One ordered stream of [`TransferEvent`]s. State names follow SPEC §7 (Sending,
//! Receiving, Paused, Delivered, Saved, Failed); `Cancelled` is the engine's terminal
//! state for a cancelled send, whose UI wording is open (PROTOCOL P10).
//!
//! Progress is reported only after it is durable (SPEC invariant 3): a `Progress` event
//! follows a checkpoint (about one per second, never more than ten), so whatever the UI
//! showed is still there after a kill or a reboot. After a restart every unfinished
//! transfer is announced again with `Added`, its state, and its durable progress.

use std::path::PathBuf;
use std::time::Duration;

use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{DeferReason, ErrorCode};

/// Minimum spacing of progress events for one transfer (≤ 10 per second).
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Which way the files move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// This device sends.
    Outgoing,
    /// This device receives.
    Incoming,
}

/// How the bytes travel right now. `Held` arrives with the held route (tasks 9–10);
/// no connection is reported as [`TransferState::Paused`] with [`PauseReason::Offline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A direct UDP path (same network or hole punched).
    Direct,
    /// Through the Synk relay.
    Relayed,
}

/// Why a transfer is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// No connection to the peer (unreachable, or the connection was lost). The engine
    /// reconnects with backoff and resumes without user action.
    Offline,
    /// Paused on this device with [`crate::Engine::pause`]; stays paused across restarts
    /// until [`crate::Engine::resume`]. (A pause on the other device arrives as
    /// `Error(ErrorCode::Paused)`.)
    User,
    /// The receiver accepted but deferred the start.
    Deferred(DeferReason),
    /// A retryable error (`Disposition::Pause`).
    Error(ErrorCode),
}

/// Transfer state (SPEC §7 file states, per transfer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    /// Outgoing: hashing, offered, or bytes moving.
    Sending,
    /// Incoming: bytes moving.
    Receiving,
    /// Not moving; resumes later from the last verified leaf.
    Paused(PauseReason),
    /// Outgoing: every file verified and saved by the receiver. Terminal.
    Delivered,
    /// Incoming: every file verified and saved. Terminal.
    Saved,
    /// Stopped by an error (`Disposition::Fail`, or `Block` for certificate and contact
    /// errors: see [`ErrorCode::disposition`]). Terminal; partial data removed.
    Failed(ErrorCode),
    /// Cancelled by a person on either side. Terminal; partial data removed.
    Cancelled {
        /// The peer cancelled (rather than this device).
        by_peer: bool,
    },
}

impl TransferState {
    /// No further events follow for this transfer.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TransferState::Delivered
                | TransferState::Saved
                | TransferState::Failed(_)
                | TransferState::Cancelled { .. }
        )
    }
}

/// One file of a transfer, as shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSummary {
    /// Display name (sanitised on the receiver).
    pub name: String,
    /// Bytes.
    pub size: u64,
}

impl TransferEvent {
    /// The transfer the event is about.
    pub fn id(&self) -> TransferId {
        match self {
            TransferEvent::Added { id, .. }
            | TransferEvent::State { id, .. }
            | TransferEvent::Progress { id, .. }
            | TransferEvent::FileDone { id, .. }
            | TransferEvent::FileFailed { id, .. }
            | TransferEvent::Route { id, .. }
            | TransferEvent::Compression { id, .. } => *id,
        }
    }
}

/// Engine events.
#[derive(Debug, Clone, PartialEq)]
pub enum TransferEvent {
    /// A transfer exists (first event for its id).
    Added {
        /// The send.
        id: TransferId,
        /// Outgoing or incoming.
        direction: Direction,
        /// The other device.
        peer: DeviceKey,
        /// Files in offer order.
        files: Vec<FileSummary>,
        /// Optional note.
        note: Option<String>,
    },
    /// State change.
    State {
        /// The send.
        id: TransferId,
        /// New state.
        state: TransferState,
    },
    /// Verified bytes so far (receiver-confirmed on the sender). Throttled.
    Progress {
        /// The send.
        id: TransferId,
        /// Bytes verified.
        done: u64,
        /// Total bytes.
        total: u64,
    },
    /// One file finished: saved here (incoming) or confirmed saved by the receiver
    /// (outgoing).
    FileDone {
        /// The send.
        id: TransferId,
        /// Position in the offer.
        file_index: u32,
        /// Where it was saved (incoming only).
        path: Option<PathBuf>,
    },
    /// One file of the send can no longer be transferred (the sender's copy changed or
    /// is gone). The other files continue; the transfer ends `Failed` once they are done.
    FileFailed {
        /// The send.
        id: TransferId,
        /// Position in the offer.
        file_index: u32,
        /// Why.
        code: ErrorCode,
    },
    /// The route used by this transfer changed.
    Route {
        /// The send.
        id: TransferId,
        /// New route.
        route: Route,
    },
    /// Compression savings, for Transfer details: leaf bytes this device moved for the
    /// transfer since it was started or loaded in this process. The receiver counts
    /// verified leaves, the sender every leaf it put on a lane. `wire_bytes` is smaller
    /// than `raw_bytes` by what compression saved. Sent with progress, when changed.
    Compression {
        /// The send.
        id: TransferId,
        /// Leaf bytes, uncompressed.
        raw_bytes: u64,
        /// The same leaves as sent on the network (payloads, without frame headers).
        wire_bytes: u64,
    },
}
