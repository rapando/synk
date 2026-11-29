//! Guest receive (`docs/PROTOCOL.md` §13): the JSON types a browser without Synk and the
//! receiving engine's local listener exchange. Serde rules as §9: unknown fields are
//! ignored, new fields are optional with `#[serde(default)]`, unknown enum values decode
//! as `Unknown`, byte values are unpadded base64url.
//!
//! The sealed parts (the manifest, a chunk, the file root) are opaque byte strings here;
//! sealing and the keyed check live in `synk-core::guest`.

use serde::{Deserialize, Serialize};

use crate::bytes::{ByteBuf, Hash, fixed_bytes};

/// Version of the guest protocol, `GuestInfo::version`.
pub const GUEST_VERSION: u32 = 1;
/// Default chunk size exponent: 4 MiB (`GuestInfo::chunk_log2`). The receiver chooses it
/// and the page reads it from `GET info`.
pub const GUEST_CHUNK_LOG2: u8 = 22;
/// Smallest chunk size exponent a receiver may choose (64 KiB).
pub const GUEST_CHUNK_LOG2_MIN: u8 = 16;
/// Largest chunk size exponent a receiver may choose (16 MiB).
pub const GUEST_CHUNK_LOG2_MAX: u8 = 24;
/// What a page assumes when `info` carries no `chunk_log2`: 256 KiB, the size of v1.
pub const GUEST_CHUNK_LOG2_LEGACY: u8 = 18;
/// Chunk size in bytes for an exponent (callers keep it within the allowed range).
pub const fn guest_chunk_size(log2: u8) -> usize {
    1usize << log2
}
/// Whether `log2` is an exponent a receiver may choose.
pub const fn guest_chunk_log2_ok(log2: u8) -> bool {
    log2 >= GUEST_CHUNK_LOG2_MIN && log2 <= GUEST_CHUNK_LOG2_MAX
}
/// Largest body of a chunk request for an exponent: 24-byte nonce, a full chunk, 16-byte tag.
pub const fn guest_max_chunk_body(log2: u8) -> usize {
    24 + guest_chunk_size(log2) + 16
}
/// Request header carrying `<counter u64>.<tag>` (§13.4).
pub const AUTH_HEADER: &str = "x-synk-auth";
/// Answer header carrying the keyed check of the body (§13.4).
pub const MAC_HEADER: &str = "x-synk-mac";
/// Request header set to `1` on the final chunk of a file.
pub const LAST_HEADER: &str = "x-synk-last";

fixed_bytes!(
    /// The link token in the path (`/g/<token>`). A bearer secret: never logged.
    GuestToken, 16, debug = redacted
);

fixed_bytes!(
    /// The link key in the fragment (`#k=<key>`). A secret: never logged, never sent.
    GuestKey, 32, debug = redacted
);

fixed_bytes!(
    /// One batch of files, chosen by the page. Accepted once per link (§13.4).
    GuestBatchId, 16, debug = short
);

/// `GET info` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestInfo {
    /// [`GUEST_VERSION`].
    pub version: u32,
    /// The owner's username, without `@`.
    pub owner: String,
    /// Seconds left in which new batches may start.
    pub window_left_s: u64,
    /// Chunk size exponent chosen by the receiver, within
    /// [`GUEST_CHUNK_LOG2_MIN`]..=[`GUEST_CHUNK_LOG2_MAX`]; default [`GUEST_CHUNK_LOG2`].
    /// A page that finds it absent assumes [`GUEST_CHUNK_LOG2_LEGACY`].
    pub chunk_log2: u8,
    /// What this link accepts.
    pub limits: GuestLimits,
}

/// Limits of one link (SPEC §4 "Guest receive").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestLimits {
    /// Largest single file in bytes.
    pub max_file_bytes: u64,
    /// Most files in one batch.
    pub max_files: u32,
    /// Most bytes received over the life of the link.
    pub max_link_bytes: u64,
}

impl Default for GuestLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 2 << 30,
            max_files: 100,
            max_link_bytes: 5 << 30,
        }
    }
}

/// `POST batches` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestBatchRequest {
    /// Chosen by the page.
    pub batch_id: GuestBatchId,
    /// A sealed [`GuestManifest`] (JSON, then XChaCha20-Poly1305 with the manifest key).
    pub manifest: ByteBuf,
}

/// The file list inside the sealed manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestManifest {
    /// The guest's own claim of what device this is (shown as such, never as a name).
    #[serde(default)]
    pub device: String,
    /// Files in send order.
    pub files: Vec<GuestManifestFile>,
}

/// One file of a [`GuestManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestManifestFile {
    /// Offered name (untrusted; sanitised on receipt).
    pub name: String,
    /// Size in bytes.
    pub size: u64,
}

/// State of a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestBatchState {
    /// Waiting for the owner's Allow.
    Waiting,
    /// Allowed: chunks are accepted.
    Allowed,
    /// The owner declined.
    Declined,
    /// Over: cancelled, stopped, expired or timed out.
    Ended,
    /// A state this version does not know.
    #[serde(other)]
    Unknown,
}

/// State of one file of an allowed batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestFileState {
    /// Chunks are being received.
    Receiving,
    /// Last chunk in; the receiver is hashing and renaming.
    Verifying,
    /// Verified and saved; [`GuestFileStatus::root`] names the file root.
    Saved,
    /// Failed; the file was removed.
    Failed,
    /// A state this version does not know.
    #[serde(other)]
    Unknown,
}

/// `GET batches/{id}` answer. The keyed check of the answer travels in
/// [`MAC_HEADER`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestBatchStatus {
    /// The batch.
    pub state: GuestBatchState,
    /// Per file, in manifest order; empty until allowed.
    #[serde(default)]
    pub files: Vec<GuestFileStatus>,
}

/// One file in a [`GuestBatchStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestFileStatus {
    /// Chunks accepted so far; the next expected chunk index.
    pub acked: u64,
    /// Where the file is.
    pub state: GuestFileState,
    /// The BLAKE3 root the receiver computed, present when `state` is `saved`, so the
    /// page can compare it with its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<Hash>,
}

/// Error answer body. `ended` is the identical answer to every access failure (§13.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestError {
    /// What went wrong.
    pub error: GuestErrorKind,
    /// `409` only: the chunk index the receiver expects next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
}

impl GuestError {
    /// An error answer without a `next`.
    pub fn new(error: GuestErrorKind) -> Self {
        Self { error, next: None }
    }
}

/// [`GuestError::error`] and the `auth` answer of the keyed check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestErrorKind {
    /// The link is over, or the request did not pass the access checks.
    Ended,
    /// The keyed check failed (retryable; no state changed).
    Auth,
    /// A chunk failed its tag, or the file failed verification.
    VerificationFailed,
    /// Over a limit, or beyond a declared size.
    TooLarge,
    /// The `batch_id` was used before, or the chunk is not the next one.
    Duplicate,
    /// Too many waiting batches.
    Busy,
    /// Not allowed yet, or the request is not valid here.
    Forbidden,
    /// No such batch or file.
    NotFound,
    /// The receiver's storage is full.
    StorageFull,
    /// An error this version does not know.
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::FromBase64;

    fn rt<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(v: &T) {
        let text = serde_json::to_string(v).expect("encodes");
        let back: T = serde_json::from_str(&text).expect("decodes");
        assert_eq!(&back, v, "json: {text}");
    }

    #[test]
    fn types_round_trip_as_json() {
        rt(&GuestInfo {
            version: GUEST_VERSION,
            owner: "alice".into(),
            window_left_s: 900,
            chunk_log2: GUEST_CHUNK_LOG2,
            limits: GuestLimits::default(),
        });
        rt(&GuestBatchRequest {
            batch_id: GuestBatchId([7; 16]),
            manifest: ByteBuf(vec![1, 2, 3]),
        });
        rt(&GuestManifest {
            device: "iPhone".into(),
            files: vec![GuestManifestFile {
                name: "a.txt".into(),
                size: 3,
            }],
        });
        rt(&GuestBatchStatus {
            state: GuestBatchState::Allowed,
            files: vec![
                GuestFileStatus {
                    acked: 2,
                    state: GuestFileState::Receiving,
                    root: None,
                },
                GuestFileStatus {
                    acked: 1,
                    state: GuestFileState::Saved,
                    root: Some(Hash([9; 32])),
                },
            ],
        });
        rt(&GuestError {
            error: GuestErrorKind::Duplicate,
            next: Some(4),
        });
    }

    #[test]
    fn wire_shapes_are_stable() {
        assert_eq!(
            serde_json::to_string(&GuestError::new(GuestErrorKind::Ended)).expect("json"),
            r#"{"error":"ended"}"#
        );
        assert_eq!(
            serde_json::to_string(&GuestError::new(GuestErrorKind::Auth)).expect("json"),
            r#"{"error":"auth"}"#
        );
        let id = GuestBatchId([0xab; 16]);
        let req = serde_json::to_string(&GuestBatchRequest {
            batch_id: id,
            manifest: ByteBuf(vec![0xff]),
        })
        .expect("json");
        assert_eq!(
            req,
            format!(r#"{{"batch_id":"{}","manifest":"_w"}}"#, id.to_base64())
        );
    }

    #[test]
    fn unknown_values_and_fields_are_tolerated() {
        let s: GuestBatchStatus = serde_json::from_str(
            r#"{"state":"paused_by_aliens","extra":1,"files":[{"acked":0,"state":"zzz","x":2}]}"#,
        )
        .expect("decodes");
        assert_eq!(s.state, GuestBatchState::Unknown);
        assert_eq!(s.files[0].state, GuestFileState::Unknown);
        let e: GuestError = serde_json::from_str(r#"{"error":"new_thing"}"#).expect("decodes");
        assert_eq!(e.error, GuestErrorKind::Unknown);
        // A status without `files` (older sender) still decodes.
        let s: GuestBatchStatus = serde_json::from_str(r#"{"state":"waiting"}"#).expect("decodes");
        assert!(s.files.is_empty());
    }

    #[test]
    fn secrets_are_redacted_and_ids_validate_length() {
        assert_eq!(
            format!("{:?}", GuestToken([5; 16])),
            "GuestToken(<redacted>)"
        );
        assert_eq!(format!("{:?}", GuestKey([5; 32])), "GuestKey(<redacted>)");
        assert!(GuestBatchId::from_base64("AAAA").is_err());
        let t = GuestToken([0xfe; 16]);
        assert_eq!(
            GuestToken::from_base64(&t.to_base64()).expect("round trip"),
            t
        );
        assert_eq!(guest_chunk_size(GUEST_CHUNK_LOG2), 4 << 20);
        assert_eq!(guest_chunk_size(GUEST_CHUNK_LOG2_LEGACY), 262_144);
        assert_eq!(guest_max_chunk_body(18), 262_184);
        assert!(guest_chunk_log2_ok(16) && guest_chunk_log2_ok(24));
        assert!(!guest_chunk_log2_ok(15) && !guest_chunk_log2_ok(25));
    }
}
