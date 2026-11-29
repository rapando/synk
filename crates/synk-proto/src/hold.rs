//! Held-file format (`docs/PROTOCOL.md` §7): what the sender uploads for an offline
//! receiver, and the byte layouts the encryption binds to.
//!
//! Construction (crypto lives in synk-core; this module fixes the bytes):
//!
//! 1. HPKE (RFC 9180) base mode, suite DHKEM(X25519, HKDF-SHA256) / HKDF-SHA256 /
//!    ChaCha20-Poly1305, to the receiver's certified `HoldKey`, with
//!    `info = `[`hpke_info`]. Sequence 0 seals the padded [`HeldHeader`].
//! 2. `content_key = Export(`[`HOLD_EXPORT_CONTEXT`]`, 32)` from the same context.
//! 3. Each leaf is sealed alone with ChaCha20-Poly1305 under `content_key`,
//!    nonce [`leaf_nonce`]`(leaf_index)`, AAD [`leaf_aad`]. Leaves are never compressed.
//! 4. The sender signs [`header_signing_bytes`] with its transport key, so the server
//!    cannot substitute a header, and the receiver knows who sent it.
//! 5. After saving the file, the receiver signs [`receipt_signing_bytes`] with its
//!    transport key ([`HoldReceipt`]); the server only relays it, and the sender marks
//!    the file Delivered only if it verifies (security review M1).

use serde::{Deserialize, Serialize};

use crate::bytes::{ByteBuf, Hash};
use crate::identity::{DeviceKey, Ed25519Signature, TransportKey};
use crate::ids::{AlbumId, HoldId, TransferId};
use crate::peer::{FileEntry, Note};

/// Current held-header layout version.
pub const HELD_HEADER_VERSION: u16 = 1;
/// HPKE suite, for documentation and logs.
pub const HOLD_HPKE_SUITE: &str = "DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305";
/// HPKE `info` prefix.
pub const HOLD_INFO_DOMAIN: &[u8] = b"synk/hold/v1/info\0";
/// HPKE exporter context for the per-file content key.
pub const HOLD_EXPORT_CONTEXT: &[u8] = b"synk/hold/v1/content-key";
/// AAD for the sealed header (HPKE sequence 0).
pub const HOLD_HEADER_AAD: &[u8] = b"synk/hold/v1/header";
/// Leaf AAD prefix.
pub const HOLD_LEAF_DOMAIN: &[u8] = b"synk/hold/v1/leaf\0";
/// Header signature prefix.
pub const HOLD_SIGNATURE_DOMAIN: &[u8] = b"synk/hold/v1/signature\0";
/// Delivery receipt signature prefix.
pub const HOLD_RECEIPT_DOMAIN: &[u8] = b"synk/hold/v1/receipt\0";
/// Current [`HoldReceipt`] layout version.
pub const HOLD_RECEIPT_VERSION: u16 = 1;
/// Largest encoded [`HoldReceipt`] the server stores (one certificate and a signature
/// are about 400 bytes).
pub const MAX_RECEIPT_LEN: usize = 4096;
/// The padded header plaintext is a multiple of this, hiding name and note lengths.
pub const HEADER_PAD_BLOCK: usize = 4096;
/// Largest sealed header the server accepts (manifest of a 5 GB file is ~600 KiB).
pub const MAX_HEADER_LEN: usize = 8 * 1024 * 1024;

/// HPKE `info`: binds the context to the hold and both device keys:
/// `HOLD_INFO_DOMAIN || hold_id (16) || sender device key (65) || receiver device key (65)`.
///
/// Everything in it is known to the receiver before the header is opened (the hold id
/// from the server, the sender from the contact list). The send and the file position
/// are inside the sealed header.
pub fn hpke_info(hold_id: &HoldId, sender: &DeviceKey, receiver: &DeviceKey) -> Vec<u8> {
    let mut out = Vec::with_capacity(HOLD_INFO_DOMAIN.len() + 16 + 65 + 65);
    out.extend_from_slice(HOLD_INFO_DOMAIN);
    out.extend_from_slice(hold_id.as_bytes());
    out.extend_from_slice(sender.as_bytes());
    out.extend_from_slice(receiver.as_bytes());
    out
}

/// ChaCha20-Poly1305 nonce for a leaf: `0u32 BE || leaf_index u64 BE`. Unique per
/// content key because every held file has its own HPKE context.
pub fn leaf_nonce(leaf_index: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&leaf_index.to_be_bytes());
    n
}

/// AAD for a leaf: `HOLD_LEAF_DOMAIN || leaf_index u64 BE || leaf_len u32 BE || last u8`.
/// Binds position and length, so leaves cannot be reordered, truncated, or extended.
pub fn leaf_aad(leaf_index: u64, leaf_len: u32, is_last: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(HOLD_LEAF_DOMAIN.len() + 13);
    out.extend_from_slice(HOLD_LEAF_DOMAIN);
    out.extend_from_slice(&leaf_index.to_be_bytes());
    out.extend_from_slice(&leaf_len.to_be_bytes());
    out.push(u8::from(is_last));
    out
}

/// Plaintext of the sealed header: everything the server must not see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldHeader {
    /// Layout version.
    pub version: u16,
    /// The send this file belongs to (also used on the direct route).
    pub transfer_id: TransferId,
    /// Position of this file in the send.
    pub file_index: u32,
    /// Number of files in the send.
    pub file_count: u32,
    /// Name, size, root hash, leaf size.
    pub file: FileEntry,
    /// The send's note (repeated in every file's header).
    #[serde(default)]
    pub note: Option<Note>,
    /// The album the send is filed in (repeated in every file's header).
    #[serde(default)]
    pub album: Option<AlbumId>,
    /// Unix seconds when the user pressed send.
    pub sent_at: i64,
    /// The file's manifest (concatenated leaf CVs; empty for files of ≤ 1 leaf).
    pub manifest: ByteBuf,
}

/// What the server stores as a hold's header object (CBOR).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldHeaderEnvelope {
    /// Layout version.
    pub version: u16,
    /// HPKE encapsulated key (32 bytes for X25519).
    pub enc: ByteBuf,
    /// HPKE ciphertext of the padded CBOR [`HeldHeader`].
    pub sealed: ByteBuf,
    /// The sender's transport key that made `signature`.
    pub sender_transport_key: TransportKey,
    /// Ed25519 signature over [`header_signing_bytes`].
    pub signature: Ed25519Signature,
}

/// Bytes the sender's transport key signs:
/// `HOLD_SIGNATURE_DOMAIN || hold_id (16) || receiver device key (65) || BLAKE3(enc || sealed)`.
/// The caller computes `sealed_digest` (this crate does no hashing).
pub fn header_signing_bytes(
    hold_id: &HoldId,
    receiver: &DeviceKey,
    sealed_digest: &Hash,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(HOLD_SIGNATURE_DOMAIN.len() + 16 + 65 + 32);
    out.extend_from_slice(HOLD_SIGNATURE_DOMAIN);
    out.extend_from_slice(hold_id.as_bytes());
    out.extend_from_slice(receiver.as_bytes());
    out.extend_from_slice(sealed_digest.as_bytes());
    out
}

/// Bytes the receiver's transport key signs when it confirms a held file:
/// `HOLD_RECEIPT_DOMAIN || hold_id (16) || transfer_id (16) || file_index u32 BE || root (32)`.
///
/// `transfer_id`, `file_index`, and `root` are inside the sealed header, so only the
/// receiver that opened it (and the sender) know them: the server cannot make a receipt
/// for a hold the receiver never opened, nor move one to another hold or file.
pub fn receipt_signing_bytes(
    hold_id: &HoldId,
    transfer_id: &TransferId,
    file_index: u32,
    root: &Hash,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(HOLD_RECEIPT_DOMAIN.len() + 16 + 16 + 4 + 32);
    out.extend_from_slice(HOLD_RECEIPT_DOMAIN);
    out.extend_from_slice(hold_id.as_bytes());
    out.extend_from_slice(transfer_id.as_bytes());
    out.extend_from_slice(&file_index.to_be_bytes());
    out.extend_from_slice(root.as_bytes());
    out
}

/// The receiver's signed confirmation that it verified and saved a held file (PROTOCOL
/// §7.3 "Delivered"). Sent CBOR-encoded in `POST /v1/holds/{id}/delivered`; the server
/// stores it opaque on the hold's tombstone and returns it with the `delivered` status
/// and in `HoldDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldReceipt {
    /// Layout version ([`HOLD_RECEIPT_VERSION`]).
    pub version: u16,
    /// The receiver's certificate whose transport key made `signature`. The sender
    /// accepts it only under the receiver's pinned device key, at a generation not
    /// below the newest it knows.
    pub cert: crate::identity::DeviceCert,
    /// Ed25519 signature over [`receipt_signing_bytes`].
    pub signature: Ed25519Signature,
}

/// Padding error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("bad header padding")]
pub struct PaddingError;

/// `u32 BE length || body || zeros`, padded to a multiple of [`HEADER_PAD_BLOCK`].
pub fn pad_header(body: &[u8]) -> Result<Vec<u8>, PaddingError> {
    let len = u32::try_from(body.len()).map_err(|_| PaddingError)?;
    let total = (4 + body.len()).div_ceil(HEADER_PAD_BLOCK) * HEADER_PAD_BLOCK;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    out.resize(total, 0);
    Ok(out)
}

/// Inverse of [`pad_header`]; padding must be zeros.
pub fn unpad_header(padded: &[u8]) -> Result<&[u8], PaddingError> {
    if !padded.len().is_multiple_of(HEADER_PAD_BLOCK) || padded.len() < 4 {
        return Err(PaddingError);
    }
    let len = u32::from_be_bytes([padded[0], padded[1], padded[2], padded[3]]) as usize;
    let end = 4usize.checked_add(len).ok_or(PaddingError)?;
    let body = padded.get(4..end).ok_or(PaddingError)?;
    if padded[end..].iter().any(|&b| b != 0) {
        return Err(PaddingError);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_binds_hold_and_both_devices() {
        let (a, b) = (DeviceKey([1; 65]), DeviceKey([2; 65]));
        let info = hpke_info(&HoldId([7; 16]), &a, &b);
        assert!(info.starts_with(HOLD_INFO_DOMAIN));
        assert_eq!(info.len(), HOLD_INFO_DOMAIN.len() + 16 + 65 + 65);
        assert_ne!(info, hpke_info(&HoldId([8; 16]), &a, &b));
        assert_ne!(info, hpke_info(&HoldId([7; 16]), &b, &a));
    }

    #[test]
    fn receipt_bytes_have_a_fixed_layout_and_bind_every_field() {
        let (h, t, root) = (HoldId([1; 16]), TransferId([2; 16]), Hash([3; 32]));
        let b = receipt_signing_bytes(&h, &t, 7, &root);
        assert!(b.starts_with(HOLD_RECEIPT_DOMAIN));
        assert_eq!(b.len(), HOLD_RECEIPT_DOMAIN.len() + 16 + 16 + 4 + 32);
        let at = HOLD_RECEIPT_DOMAIN.len();
        assert_eq!(&b[at..at + 16], h.as_bytes());
        assert_eq!(&b[at + 16..at + 32], t.as_bytes());
        assert_eq!(&b[at + 32..at + 36], &7u32.to_be_bytes());
        assert_eq!(&b[at + 36..], root.as_bytes());
        assert_ne!(b, receipt_signing_bytes(&HoldId([9; 16]), &t, 7, &root));
        assert_ne!(b, receipt_signing_bytes(&h, &TransferId([9; 16]), 7, &root));
        assert_ne!(b, receipt_signing_bytes(&h, &t, 8, &root));
        assert_ne!(b, receipt_signing_bytes(&h, &t, 7, &Hash([9; 32])));
        // Its own domain: never a header signature's bytes.
        assert_ne!(HOLD_RECEIPT_DOMAIN, HOLD_SIGNATURE_DOMAIN);
    }

    #[test]
    fn receipt_round_trips_through_cbor_within_its_bound() {
        use crate::identity::{DEVICE_CERT_VERSION, DeviceCert, EcdsaSignature, HoldKey};
        let receipt = HoldReceipt {
            version: HOLD_RECEIPT_VERSION,
            cert: DeviceCert {
                version: DEVICE_CERT_VERSION,
                device_key: DeviceKey([4; 65]),
                transport_key: TransportKey([5; 32]),
                hold_key: HoldKey([6; 32]),
                generation: 3,
                issued_at: 1_763_000_000,
                signature: EcdsaSignature::from_der(vec![7; 72]).expect("der"),
            },
            signature: Ed25519Signature([8; 64]),
        };
        let bytes = crate::codec::to_cbor(&receipt).expect("encodes");
        assert!(bytes.len() <= MAX_RECEIPT_LEN, "{}", bytes.len());
        let back: HoldReceipt = crate::codec::from_cbor(&bytes).expect("decodes");
        assert_eq!(back, receipt);
    }

    #[test]
    fn nonces_are_distinct_per_leaf() {
        assert_ne!(leaf_nonce(0), leaf_nonce(1));
        assert_eq!(leaf_nonce(1)[11], 1);
        assert_eq!(&leaf_nonce(u64::MAX)[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn aad_binds_position_length_and_last_flag() {
        let a = leaf_aad(3, 100, false);
        assert_ne!(a, leaf_aad(4, 100, false));
        assert_ne!(a, leaf_aad(3, 99, false));
        assert_ne!(a, leaf_aad(3, 100, true));
    }

    #[test]
    fn padding_round_trip_and_strictness() {
        for n in [0usize, 1, 4091, 4092, 4093, 10_000] {
            let body = vec![7u8; n];
            let padded = pad_header(&body).expect("pads");
            assert_eq!(padded.len() % HEADER_PAD_BLOCK, 0);
            assert_eq!(unpad_header(&padded), Ok(body.as_slice()));
        }
        let mut padded = pad_header(b"abc").expect("pads");
        padded[100] = 1;
        assert_eq!(unpad_header(&padded), Err(PaddingError));
        assert_eq!(unpad_header(&[0u8; 10]), Err(PaddingError));
        let mut lying = pad_header(b"abc").expect("pads");
        lying[..4].copy_from_slice(&5000u32.to_be_bytes());
        assert_eq!(unpad_header(&lying), Err(PaddingError));
    }
}
