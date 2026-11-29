//! Peer-to-peer protocol messages (`docs/PROTOCOL.md` §4).
//!
//! One QUIC connection per pair of devices, ALPN [`ALPN`]. Streams:
//!
//! - **Control stream**: the first bidirectional stream, opened by the dialer. Carries
//!   [`ControlMessage`]s as length-prefixed CBOR frames (see [`crate::codec`]), both
//!   directions, for every transfer between the two devices.
//! - **Lanes**: further bidirectional streams opened by the *receiver* of a transfer.
//!   The receiver writes [`LaneRequest`]s; the sender answers each with a run of binary
//!   [`FrameHeader`] + payload frames, in request order. Several lanes run in parallel.
//!
//! Compatibility rules: new optional fields carry `#[serde(default)]` and old decoders
//! ignore unknown fields, so adding a field never needs a version bump. A new message
//! type is decoded by old peers as [`crate::codec::DecodeError::UnknownType`], which
//! they answer with [`ErrorCode::Unsupported`] and otherwise ignore.

use serde::{Deserialize, Serialize};

use crate::bytes::Hash;
use crate::chunking::IndexSet;
use crate::identity::DeviceCert;
use crate::ids::{AlbumId, TransferId};
use crate::username::Username;

/// QUIC ALPN for the peer protocol. The number is the *major* version: a breaking
/// change gets a new ALPN and endpoints accept both during the transition.
pub const ALPN: &[u8] = b"synk/1";

/// Maximum characters (Unicode scalar values) in a note (SPEC §7: ≤ 500 characters).
pub const NOTE_MAX_CHARS: usize = 500;
/// Maximum UTF-8 bytes in a note (500 characters of at most 4 bytes).
pub const NOTE_MAX_BYTES: usize = 2000;
/// Maximum UTF-8 bytes in an offered file name (receivers sanitise further).
pub const FILE_NAME_MAX_BYTES: usize = 255;
/// Maximum files in one send.
pub const MAX_FILES_PER_OFFER: usize = 10_000;
/// Maximum leaf ranges in one [`LeafRequest`].
pub const MAX_ITEMS_PER_LEAF_REQUEST: usize = 1024;
/// Maximum leaves in one [`LeafRequest`] across all its items (64 × 256 KiB = 16 MiB,
/// the top of the adaptive request range). Senders answer larger requests with an
/// `Error` frame (`bad_message`).
pub const MAX_LEAVES_PER_LEAF_REQUEST: u64 = 64;
/// Maximum manifest entries in one [`ManifestRequest`] (2 MiB of CVs).
pub const MAX_CVS_PER_MANIFEST_REQUEST: u64 = 65_536;

/// A note attached to a send. Validated on construction and on decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Note(String);

/// A note is too long.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a note has at most 500 characters")]
pub struct NoteTooLong;

impl Note {
    /// Checks the length limits.
    pub fn new(text: String) -> Result<Self, NoteTooLong> {
        if text.len() <= NOTE_MAX_BYTES && text.chars().count() <= NOTE_MAX_CHARS {
            Ok(Self(text))
        } else {
            Err(NoteTooLong)
        }
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Note {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

/// Every message on the control stream.
///
/// Encoded adjacently tagged: `{"type": "<snake_case name>", "body": {...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum ControlMessage {
    /// First message from each side; nothing else is sent before both are verified.
    Hello(Hello),
    /// Sender → receiver: a new send, or the same send again after a reconnect.
    Offer(Offer),
    /// Receiver → sender: accepted; the receiver will open lanes and pull.
    Accept(Accept),
    /// Receiver → sender: accepted but not started yet (for example waiting for Wi-Fi).
    Defer(Defer),
    /// Receiver → sender: refused.
    Decline(Decline),
    /// Receiver → sender after a reconnect: what the receiver has verified.
    Resume(Resume),
    /// Sender → receiver: answer to [`Resume`].
    ResumeAck(ResumeAck),
    /// Receiver → sender: durable progress (sent after each checkpoint, ≤ 2 per second).
    Progress(Progress),
    /// Receiver → sender: files verified against their root hash and saved.
    Delivered(Delivered),
    /// Sender → receiver: delivery recorded; the receiver may drop its resume state.
    DeliveredAck(DeliveredAck),
    /// Either side: stop the transfer and delete partial data and resume state.
    Cancel(Cancel),
    /// Either side: cancellation recorded.
    CancelAck(CancelAck),
    /// Either side: a request failed.
    Error(PeerError),
    /// Album owner → member: the album's full state (`docs/PROTOCOL.md` §4.6). Only sent
    /// to peers whose `Hello` lists [`FEATURE_ALBUMS`].
    AlbumSync(AlbumSync),
    /// Member → album owner: the member left the album (§4.6).
    AlbumLeave(AlbumLeave),
}

/// `Hello.features` entry: the device understands [`AlbumSync`] and [`AlbumLeave`].
pub const FEATURE_ALBUMS: &str = "albums";
/// Maximum characters in an album name.
pub const ALBUM_NAME_MAX_CHARS: usize = 40;
/// Maximum members of one album (owner included).
pub const ALBUM_MEMBERS_MAX: usize = 100;

/// Session opening. Each side sends one; see `docs/PROTOCOL.md` §4.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Highest protocol version spoken.
    pub protocol_version: u16,
    /// Lowest protocol version spoken.
    pub min_protocol_version: u16,
    /// The sender's current device certificate; its `transport_key` must equal the
    /// connection's authenticated remote endpoint id.
    pub cert: DeviceCert,
    /// App build, for diagnostics only (≤ 64 bytes).
    #[serde(default)]
    pub app_version: String,
    /// Optional capabilities (for example `"zstd"`). Unknown names are ignored.
    #[serde(default)]
    pub features: Vec<String>,
    /// Random value chosen when the sending process started (0 = not stated). A new
    /// connection whose `Hello` carries a different non-zero value than the session
    /// already held with that device comes from a restarted peer: the old connection
    /// is dead and the new one replaces it (`docs/PROTOCOL.md` §4.1).
    #[serde(default)]
    pub instance: u64,
    /// Names this connection: a random non-zero value chosen by the side that dialled
    /// it; the accepting side sends 0 (as do peers that predate the field). Both
    /// devices know the session by the dialer's value (`docs/PROTOCOL.md` §4.1).
    #[serde(default)]
    pub session: u64,
    /// Dialer only: the `session` of an earlier connection with this device that the
    /// dialer has given up on (closed on its side, or left behind because the dialer's
    /// address changed while it was the accepting side). A device that still holds
    /// that connection replaces it with this one at once. 0 = none.
    #[serde(default)]
    pub replaces: u64,
}

/// One file in an [`Offer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Display name chosen by the sender (≤ 255 bytes). The receiver sanitises it
    /// before touching the file system.
    pub name: String,
    /// Exact size in bytes.
    pub size: u64,
    /// `BLAKE3(file)`.
    pub root: Hash,
    /// Leaf size as `log2` (v1 senders use 18 = 256 KiB).
    pub leaf_log2: u8,
    /// Sender-side modification time, Unix seconds, if known.
    #[serde(default)]
    pub modified_at: Option<i64>,
}

/// A send: one or more files plus an optional note. Idempotent by `transfer_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// The send.
    pub transfer_id: TransferId,
    /// Unix seconds when the user pressed send.
    pub sent_at: i64,
    /// Files in display order; `file_index` everywhere is the position in this list.
    pub files: Vec<FileEntry>,
    /// Optional note.
    #[serde(default)]
    pub note: Option<Note>,
    /// Files this send into a shared album. Honoured by the receiver only when the
    /// sender is a member of an album the receiver holds; otherwise ignored.
    #[serde(default)]
    pub album: Option<AlbumId>,
}

/// The full state of one album, sent by its owner to every member (and, with
/// `deleted`, to members removed from it or when it is deleted). Higher `version` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumSync {
    /// The album.
    pub album: AlbumId,
    /// Starts at 1 and rises with every change the owner makes.
    pub version: u64,
    /// 1..=40 characters, trimmed.
    pub name: String,
    /// The owner's username (the sender).
    pub owner: Username,
    /// Everyone in the album, owner included.
    pub members: Vec<Username>,
    /// Unix seconds when the owner created it.
    pub created_at: i64,
    /// Tombstone: the album is gone for the receiver (deleted, or the receiver was
    /// removed). `name`, `members` are then informational.
    #[serde(default)]
    pub deleted: bool,
}

/// A member leaves an album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumLeave {
    /// The album.
    pub album: AlbumId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    /// The send.
    pub transfer_id: TransferId,
}

/// Why the receiver deferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeferReason {
    /// The receiver is on mobile data and the send is over the prompt threshold.
    WaitingForWifi,
    /// Not enough free space right now.
    LowStorage,
    /// A reason this version does not know.
    #[serde(other)]
    Other,
}

/// Accept later. The sender shows Paused and waits for `Accept` or `Resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Defer {
    /// The send.
    pub transfer_id: TransferId,
    /// Why.
    pub reason: DeferReason,
}

/// Refuse an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decline {
    /// The send.
    pub transfer_id: TransferId,
    /// Why.
    pub code: ErrorCode,
}

/// What the receiver holds for one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileProgress {
    /// Position in the offer.
    pub file_index: u32,
    /// Root hash from the offer, so the sender can detect a mismatched transfer.
    pub root: Hash,
    /// Leaves verified and durably recorded.
    pub verified: IndexSet,
    /// The whole file is verified and saved.
    #[serde(default)]
    pub saved: bool,
}

/// Receiver's resume statement after any reconnect, sent for every unfinished incoming
/// transfer with this peer. The sender checks it against its own record and answers
/// [`ResumeAck`]; the receiver then pulls only what is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    /// The send.
    pub transfer_id: TransferId,
    /// Per file (all files of the offer, in order).
    pub files: Vec<FileProgress>,
}

/// Sender's answer to [`Resume`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeAck {
    /// The send.
    pub transfer_id: TransferId,
    /// `None` = continue. Otherwise the transfer cannot resume (for example
    /// [`ErrorCode::UnknownTransfer`] or [`ErrorCode::Cancelled`]).
    #[serde(default)]
    pub error: Option<ErrorCode>,
    /// Files the sender can no longer read or that changed on disk; the receiver
    /// marks them Failed and continues with the rest.
    #[serde(default)]
    pub unavailable: Vec<u32>,
}

/// Durable progress report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// The send.
    pub transfer_id: TransferId,
    /// Files whose verified set changed since the last report.
    pub files: Vec<FileProgress>,
}

/// Files fully verified and saved by the receiver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivered {
    /// The send.
    pub transfer_id: TransferId,
    /// File indices.
    pub files: Vec<u32>,
}

/// Delivery recorded by the sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredAck {
    /// The send.
    pub transfer_id: TransferId,
    /// File indices.
    pub files: Vec<u32>,
}

/// Why a transfer was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    /// A person cancelled it.
    User,
    /// The engine gave up (see the accompanying error code).
    Failed,
    /// A reason this version does not know.
    #[serde(other)]
    Other,
}

/// Cancel a transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cancel {
    /// The send.
    pub transfer_id: TransferId,
    /// Why.
    pub reason: CancelReason,
    /// Detail when `reason` is `Failed`.
    #[serde(default)]
    pub code: Option<ErrorCode>,
}

/// Cancellation recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelAck {
    /// The send.
    pub transfer_id: TransferId,
}

/// Error codes on the peer link. The UI never sees these directly; the engine maps
/// each to a file state with [`ErrorCode::disposition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// No common protocol version.
    ProtocolVersion,
    /// The certificate in `Hello` is invalid or does not match the pinned device key
    /// or the connection's endpoint id.
    BadCertificate,
    /// The peer is not a connected contact.
    NotContact,
    /// A message was malformed or out of order.
    BadMessage,
    /// A message type or parameter (for example a leaf size) is not supported.
    Unsupported,
    /// The transfer id is not known to the peer.
    UnknownTransfer,
    /// The transfer was cancelled.
    Cancelled,
    /// The sender's file changed or disappeared since the offer.
    SourceChanged,
    /// The sender cannot read the file right now (for example storage unmounted).
    SourceUnavailable,
    /// The receiver ran out of storage.
    StorageFull,
    /// The send is larger than the receiver accepts.
    TooLarge,
    /// Data repeatedly failed verification; the sender's copy is unreadable or corrupt.
    VerificationFailed,
    /// Temporary overload; try again later.
    Busy,
    /// A person paused the transfer on the device reporting this.
    Paused,
    /// Unexpected internal failure.
    Internal,
    /// The hold store refused the file: over the limit per file or per sender
    /// (PROTOCOL §4.5; found by the sender, which then fails the send).
    QuotaExceeded,
    /// A code this version does not know.
    #[serde(other)]
    Unknown,
}

/// What an error means for the transfer and therefore for the UI file state
/// (SPEC §7: Sending, Receiving, Paused, Held, Delivered, Saved, Expired, Failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Keep the transfer; show Paused and retry automatically.
    Pause,
    /// Stop the transfer; show Failed (with Send again on the sender).
    Fail,
    /// Stop the transfer and block the contact until the key question is resolved;
    /// show Failed plus the key-change warning.
    Block,
}

impl ErrorCode {
    /// How the engine treats this error.
    pub fn disposition(self) -> Disposition {
        match self {
            ErrorCode::StorageFull
            | ErrorCode::SourceUnavailable
            | ErrorCode::Busy
            | ErrorCode::Paused
            | ErrorCode::Internal
            | ErrorCode::Unknown => Disposition::Pause,
            ErrorCode::BadCertificate | ErrorCode::NotContact => Disposition::Block,
            ErrorCode::ProtocolVersion
            | ErrorCode::BadMessage
            | ErrorCode::Unsupported
            | ErrorCode::UnknownTransfer
            | ErrorCode::Cancelled
            | ErrorCode::SourceChanged
            | ErrorCode::TooLarge
            | ErrorCode::QuotaExceeded
            | ErrorCode::VerificationFailed => Disposition::Fail,
        }
    }
}

/// An error report on the control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerError {
    /// The transfer concerned, if any.
    #[serde(default)]
    pub transfer_id: Option<TransferId>,
    /// What went wrong.
    pub code: ErrorCode,
    /// Diagnostic text (≤ 256 bytes). Never contains keys, tokens, or file contents.
    #[serde(default)]
    pub detail: String,
}

/// A request on a lane (receiver → sender).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum LaneRequest {
    /// Send these leaves.
    Leaves(LeafRequest),
    /// Send these manifest entries.
    Manifest(ManifestRequest),
}

/// A run of leaves in one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafRange {
    /// Position in the offer.
    pub file_index: u32,
    /// First leaf.
    pub start: u64,
    /// One past the last leaf.
    pub end: u64,
}

/// Request leaves. Items may span several files (small-file batching). The sender
/// answers with one [`FrameKind::Leaf`] frame per leaf, in item order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafRequest {
    /// The send.
    pub transfer_id: TransferId,
    /// Up to [`MAX_ITEMS_PER_LEAF_REQUEST`] ranges.
    pub items: Vec<LeafRange>,
    /// The receiver accepts zstd-encoded leaves.
    #[serde(default)]
    pub zstd: bool,
}

/// Request manifest entries `start..end` of one file. Answered with one
/// [`FrameKind::Manifest`] frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRequest {
    /// The send.
    pub transfer_id: TransferId,
    /// Position in the offer.
    pub file_index: u32,
    /// First leaf whose CV is wanted.
    pub start: u64,
    /// One past the last (at most [`MAX_CVS_PER_MANIFEST_REQUEST`] entries).
    pub end: u64,
}

/// Kind of a lane response frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// One leaf of file data.
    Leaf = 1,
    /// Manifest entries (`raw_len / 32` CVs starting at leaf `index`).
    Manifest = 2,
    /// The sender cannot serve the item; the payload is a CBOR [`PeerError`].
    Error = 3,
}

/// Payload encoding of a lane frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Encoding {
    /// Bytes as stored.
    Raw = 0,
    /// One zstd frame; decompresses to exactly `raw_len` bytes.
    Zstd = 1,
}

/// Fixed 24-byte header in front of every lane response payload:
///
/// ```text
/// kind u8 | encoding u8 | reserved u16 (0) | file_index u32 | index u64 | raw_len u32 | wire_len u32
/// ```
///
/// All integers big-endian. `wire_len` bytes of payload follow. For a leaf, `raw_len`
/// is the leaf length and the BLAKE3 check is over the *decoded* (raw) bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// Frame kind.
    pub kind: FrameKind,
    /// Payload encoding.
    pub encoding: Encoding,
    /// Position of the file in the offer.
    pub file_index: u32,
    /// Leaf index (`Leaf`), first CV's leaf index (`Manifest`), or 0 (`Error`).
    pub index: u64,
    /// Decoded payload length.
    pub raw_len: u32,
    /// Payload length on the wire.
    pub wire_len: u32,
}

/// Error decoding a [`FrameHeader`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameHeaderError {
    /// Unknown kind byte.
    #[error("unknown frame kind {0}")]
    Kind(u8),
    /// Unknown encoding byte.
    #[error("unknown frame encoding {0}")]
    Encoding(u8),
    /// Reserved bits set.
    #[error("reserved header bits set")]
    Reserved,
}

impl FrameHeader {
    /// Encoded size.
    pub const LEN: usize = 24;

    /// Encodes the header.
    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0] = self.kind as u8;
        out[1] = self.encoding as u8;
        // out[2..4] reserved, zero.
        out[4..8].copy_from_slice(&self.file_index.to_be_bytes());
        out[8..16].copy_from_slice(&self.index.to_be_bytes());
        out[16..20].copy_from_slice(&self.raw_len.to_be_bytes());
        out[20..24].copy_from_slice(&self.wire_len.to_be_bytes());
        out
    }

    /// Decodes and validates a header. Length limits are checked by the caller, which
    /// knows the leaf layout.
    pub fn decode(bytes: &[u8; Self::LEN]) -> Result<Self, FrameHeaderError> {
        let kind = match bytes[0] {
            1 => FrameKind::Leaf,
            2 => FrameKind::Manifest,
            3 => FrameKind::Error,
            k => return Err(FrameHeaderError::Kind(k)),
        };
        let encoding = match bytes[1] {
            0 => Encoding::Raw,
            1 => Encoding::Zstd,
            e => return Err(FrameHeaderError::Encoding(e)),
        };
        if bytes[2] != 0 || bytes[3] != 0 {
            return Err(FrameHeaderError::Reserved);
        }
        let u32_at =
            |i: usize| u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        let mut idx = [0u8; 8];
        idx.copy_from_slice(&bytes[8..16]);
        Ok(Self {
            kind,
            encoding,
            file_index: u32_at(4),
            index: u64::from_be_bytes(idx),
            raw_len: u32_at(16),
            wire_len: u32_at(20),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_limits() {
        assert!(Note::new("é".repeat(500)).is_ok());
        assert_eq!(Note::new("a".repeat(501)), Err(NoteTooLong));
        // 500 four-byte characters are exactly 2000 bytes.
        assert!(Note::new("😀".repeat(500)).is_ok());
        assert!(serde_json::from_str::<Note>(&format!("\"{}\"", "a".repeat(501))).is_err());
    }

    #[test]
    fn frame_header_round_trip() {
        let h = FrameHeader {
            kind: FrameKind::Leaf,
            encoding: Encoding::Zstd,
            file_index: 7,
            index: 0x0102_0304_0506_0708,
            raw_len: 262_144,
            wire_len: 1234,
        };
        let bytes = h.encode();
        assert_eq!(FrameHeader::decode(&bytes), Ok(h));
        let mut bad = bytes;
        bad[0] = 9;
        assert_eq!(FrameHeader::decode(&bad), Err(FrameHeaderError::Kind(9)));
        let mut bad = bytes;
        bad[1] = 2;
        assert_eq!(
            FrameHeader::decode(&bad),
            Err(FrameHeaderError::Encoding(2))
        );
        let mut bad = bytes;
        bad[3] = 1;
        assert_eq!(FrameHeader::decode(&bad), Err(FrameHeaderError::Reserved));
    }

    #[test]
    fn dispositions() {
        assert_eq!(ErrorCode::StorageFull.disposition(), Disposition::Pause);
        assert_eq!(ErrorCode::SourceChanged.disposition(), Disposition::Fail);
        assert_eq!(ErrorCode::BadCertificate.disposition(), Disposition::Block);
        assert_eq!(ErrorCode::Unknown.disposition(), Disposition::Pause);
        assert_eq!(ErrorCode::Paused.disposition(), Disposition::Pause);
    }

    #[test]
    fn unknown_error_codes_decode_as_unknown() {
        let code: ErrorCode = serde_json::from_str("\"some_future_code\"").expect("decodes");
        assert_eq!(code, ErrorCode::Unknown);
    }
}
