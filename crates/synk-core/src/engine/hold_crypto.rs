//! Held-file encryption (`docs/PROTOCOL.md` §7.1). Pure functions: no I/O, no clock, no
//! network. Byte layouts (`info`, AAD, nonce, signing bytes, padding) come from
//! `synk_proto::hold`; this module only applies reviewed primitives to them:
//!
//! - **Header**: HPKE (RFC 9180) base mode, DHKEM(X25519, HKDF-SHA256) / HKDF-SHA256 /
//!   ChaCha20-Poly1305, crate `hpke` 0.15.1, to the receiver's certified hold key, with
//!   `info = hpke_info(hold id, sender device key, receiver device key)`. Sequence 0 seals
//!   the padded CBOR [`HeldHeader`]; nothing else is ever sealed with the HPKE context.
//! - **Content key**: `Export("synk/hold/v1/content-key", 32)` from the same context.
//! - **Leaves**: ChaCha20-Poly1305 (`chacha20poly1305` 0.11.0) under the content key,
//!   nonce = leaf index, AAD = index, length, and last flag.
//! - **Envelope**: Ed25519 signature by the sender's transport key over the hold id, the
//!   receiver's device key, and `BLAKE3(enc || sealed)`.
//! - **Content key at rest** (sender, while an upload is unfinished): wrapped with
//!   ChaCha20-Poly1305 under `BLAKE3-derive-key(transport secret)`, random nonce, AAD =
//!   transfer, file, hold. The state directory alone never yields a content key.
//!
//! Nonce discipline: a content key belongs to one hold of one file, and leaf `i` of that
//! file is the only plaintext ever sealed under nonce `i`. The caller guarantees "the
//! same plaintext every time" by checking each leaf against the file's manifest before
//! sealing (engine `hold_send`); sealing is deterministic, so a leaf sealed again after
//! a crash is byte-identical to the first time.
//!
//! Secrets ([`ContentKey`], HPKE keys) are wiped when dropped where the crates allow and
//! never appear in `Debug` output or error text.

use std::fmt;

use chacha20poly1305::aead::inout::InOutBuf;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, KeyInit};
use hpke::rand_core::{CryptoRng, Infallible, TryCryptoRng, TryRng};
use hpke::{Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable};
use ring::rand::{SecureRandom, SystemRandom};
use synk_proto::ByteBuf;
use synk_proto::Hash;
use synk_proto::chunking::{HOLD_AEAD_TAG_LEN, LeafLayout};
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::hold::{
    HEADER_PAD_BLOCK, HELD_HEADER_VERSION, HOLD_EXPORT_CONTEXT, HOLD_HEADER_AAD,
    HOLD_RECEIPT_VERSION, HeldHeader, HeldHeaderEnvelope, HoldReceipt, MAX_HEADER_LEN,
    MAX_RECEIPT_LEN, header_signing_bytes, hpke_info, leaf_aad, leaf_nonce, pad_header,
    receipt_signing_bytes, unpad_header,
};
use synk_proto::identity::{DeviceCert, DeviceKey, Ed25519Signature, HoldKey, TransportKey};
use synk_proto::ids::{HoldId, TransferId};
use synk_proto::verify::verify_transport_signature;
use zeroize::Zeroizing;

use crate::identity::{HoldSecret, TransportSecret};

type Kem = hpke::kem::X25519HkdfSha256;
type Kdf = hpke::kdf::HkdfSha256;
type Aead = hpke::aead::ChaCha20Poly1305;

/// Length of the HPKE encapsulated key (an X25519 public key).
pub(crate) const ENC_LEN: usize = 32;
/// AEAD tag length (header and leaves).
pub(crate) const TAG_LEN: usize = HOLD_AEAD_TAG_LEN as usize;
/// Length of a wrapped content key: nonce, ciphertext, tag.
pub(crate) const WRAPPED_KEY_LEN: usize = 12 + 32 + TAG_LEN;

/// `derive_key` context of the key that wraps content keys in the sender's state.
const WRAP_KEY_CONTEXT: &str = "synk/hold/v1/state-wrap-key";
/// AAD prefix of a wrapped content key.
const WRAP_AAD_DOMAIN: &[u8] = b"synk/hold/v1/state-wrap\0";

/// Why a held object was not produced or not accepted. Carries no key or content bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HoldCryptoError {
    /// The system random generator failed.
    #[error("no randomness available")]
    Random,
    /// The receiver's hold key is not a usable X25519 key.
    #[error("the receiver's hold key is invalid")]
    RecipientKey,
    /// The header is too large to seal.
    #[error("the held header is too large")]
    HeaderTooLarge,
    /// Sealing failed (cannot happen with valid inputs).
    #[error("sealing failed")]
    Seal,
    /// The envelope is malformed (version, lengths, encoding).
    #[error("malformed held-file envelope")]
    Envelope,
    /// The envelope was not signed by the sender's certified transport key.
    #[error("the held-file signature does not verify")]
    Signature,
    /// The header does not open with this device's hold key for this hold and sender.
    #[error("the held header does not open")]
    Open,
    /// The opened header is malformed (padding, encoding, version).
    #[error("malformed held header")]
    Header,
    /// A sealed leaf has the wrong length or does not authenticate.
    #[error("a held leaf does not authenticate")]
    Leaf,
    /// A stored content key does not unwrap (other transport key, or damaged).
    #[error("the stored content key does not unwrap")]
    Wrap,
}

/// The per-file key that seals leaves. Wiped when dropped; never printed.
#[derive(Clone)]
pub(crate) struct ContentKey(Zeroizing<[u8; 32]>);

impl fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ContentKey(<redacted>)")
    }
}

impl ContentKey {
    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// The cipher for this key's leaves.
    pub(crate) fn cipher(&self) -> LeafCipher {
        LeafCipher(ChaCha20Poly1305::new((&*self.0).into()))
    }
}

/// A header sealed for the receiver, and the content key of its file.
pub(crate) struct SealedHeader {
    /// HPKE encapsulated key.
    pub enc: [u8; ENC_LEN],
    /// HPKE ciphertext of the padded header.
    pub sealed: Vec<u8>,
    /// Seals the file's leaves.
    pub content_key: ContentKey,
}

impl fmt::Debug for SealedHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SealedHeader({} bytes)", self.sealed.len())
    }
}

/// The system generator behind the infallible interface HPKE wants. A failure is
/// remembered (and the output zeroed); the caller checks [`SystemRng::failed`] before
/// anything derived from the output is used.
struct SystemRng {
    rng: SystemRandom,
    failed: bool,
}

impl SystemRng {
    fn new() -> Self {
        Self {
            rng: SystemRandom::new(),
            failed: false,
        }
    }
}

impl TryRng for SystemRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        if self.failed || self.rng.fill(dst).is_err() {
            self.failed = true;
            dst.fill(0);
        }
        Ok(())
    }
}

impl TryCryptoRng for SystemRng {}

/// The padded plaintext of `header` (CBOR, length prefix, zeros to a 4 KiB multiple).
fn padded_header(header: &HeldHeader) -> Result<Zeroizing<Vec<u8>>, HoldCryptoError> {
    let body = Zeroizing::new(to_cbor(header).map_err(|_| HoldCryptoError::HeaderTooLarge)?);
    let padded = pad_header(&body).map_err(|_| HoldCryptoError::HeaderTooLarge)?;
    Ok(Zeroizing::new(padded))
}

/// Length of the sealed header of `header`: its padded plaintext plus the tag.
pub(crate) fn sealed_len(header: &HeldHeader) -> Result<usize, HoldCryptoError> {
    Ok(padded_header(header)?.len() + TAG_LEN)
}

/// Length of the envelope (the stored header object) around a sealed header of
/// `sealed_len` bytes. Fixed by the lengths alone, so the hold can be created (the
/// server wants `header_len` up front) before anything is sealed or signed.
pub(crate) fn envelope_len(sealed_len: usize) -> Result<usize, HoldCryptoError> {
    let dummy = HeldHeaderEnvelope {
        version: HELD_HEADER_VERSION,
        enc: ByteBuf(vec![0; ENC_LEN]),
        sealed: ByteBuf(vec![0; sealed_len]),
        sender_transport_key: TransportKey([0; 32]),
        signature: Ed25519Signature([0; 64]),
    };
    let len = to_cbor(&dummy)
        .map_err(|_| HoldCryptoError::HeaderTooLarge)?
        .len();
    if len > MAX_HEADER_LEN {
        return Err(HoldCryptoError::HeaderTooLarge);
    }
    Ok(len)
}

fn seal_header_with(
    rng: &mut impl CryptoRng,
    header: &HeldHeader,
    hold_id: &HoldId,
    sender: &DeviceKey,
    receiver: &DeviceKey,
    receiver_hold_key: &HoldKey,
) -> Result<SealedHeader, HoldCryptoError> {
    let padded = padded_header(header)?;
    let pk = <Kem as KemTrait>::PublicKey::from_bytes(receiver_hold_key.as_bytes())
        .map_err(|_| HoldCryptoError::RecipientKey)?;
    let info = hpke_info(hold_id, sender, receiver);
    // Fails only for a hold key that gives an all-zero shared secret (a small-order
    // point), which RFC 9180 §7.1.4 tells senders to refuse.
    let (enc, mut ctx) =
        hpke::setup_sender_with_rng::<Aead, Kdf, Kem>(&OpModeS::Base, &pk, &info, rng)
            .map_err(|_| HoldCryptoError::RecipientKey)?;
    let sealed = ctx
        .seal(&padded, HOLD_HEADER_AAD)
        .map_err(|_| HoldCryptoError::Seal)?;
    let mut key = Zeroizing::new([0u8; 32]);
    ctx.export(HOLD_EXPORT_CONTEXT, &mut *key)
        .map_err(|_| HoldCryptoError::Seal)?;
    let mut enc_bytes = [0u8; ENC_LEN];
    enc_bytes.copy_from_slice(&enc.to_bytes());
    Ok(SealedHeader {
        enc: enc_bytes,
        sealed,
        content_key: ContentKey(key),
    })
}

/// Seals `header` for the receiver's hold key under a fresh HPKE context bound to
/// `hold_id` and both device keys, and exports the file's content key.
pub(crate) fn seal_header(
    header: &HeldHeader,
    hold_id: &HoldId,
    sender: &DeviceKey,
    receiver: &DeviceKey,
    receiver_hold_key: &HoldKey,
) -> Result<SealedHeader, HoldCryptoError> {
    let mut rng = SystemRng::new();
    let sealed = seal_header_with(
        &mut rng,
        header,
        hold_id,
        sender,
        receiver,
        receiver_hold_key,
    );
    if rng.failed {
        // Whatever was derived from the failed generator is dropped (and wiped) here.
        return Err(HoldCryptoError::Random);
    }
    sealed
}

fn sealed_digest(enc: &[u8], sealed: &[u8]) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(enc);
    h.update(sealed);
    Hash(*h.finalize().as_bytes())
}

/// The envelope the server stores: `enc`, the sealed header, and the sender's transport
/// key and its signature over the hold id, the receiver, and both of the former.
/// Ed25519 is deterministic, so signing again gives the same envelope.
pub(crate) fn sign_envelope(
    transport: &TransportSecret,
    hold_id: &HoldId,
    receiver: &DeviceKey,
    enc: &[u8; ENC_LEN],
    sealed: Vec<u8>,
) -> Result<Vec<u8>, HoldCryptoError> {
    let bytes = header_signing_bytes(hold_id, receiver, &sealed_digest(enc, &sealed));
    let signature = transport
        .sign(&bytes)
        .map_err(|_| HoldCryptoError::Signature)?;
    let sender_transport_key = transport.public().map_err(|_| HoldCryptoError::Signature)?;
    let envelope = HeldHeaderEnvelope {
        version: HELD_HEADER_VERSION,
        enc: ByteBuf(enc.to_vec()),
        sealed: ByteBuf(sealed),
        sender_transport_key,
        signature,
    };
    to_cbor(&envelope).map_err(|_| HoldCryptoError::HeaderTooLarge)
}

/// This device's delivery receipt for a held file it verified and saved (security
/// review M1, PROTOCOL §7.3 "Delivered"): a CBOR `HoldReceipt` with its current
/// certificate and its transport key's Ed25519 signature over `receipt_signing_bytes`
/// (hold, transfer, file, root). The sender checks it with
/// `synk_proto::verify::verify_hold_receipt` before it marks the file delivered.
pub(crate) fn sign_receipt(
    transport: &TransportSecret,
    cert: &DeviceCert,
    hold_id: &HoldId,
    transfer_id: &TransferId,
    file_index: u32,
    root: &Hash,
) -> Result<ByteBuf, HoldCryptoError> {
    let public = transport.public().map_err(|_| HoldCryptoError::Signature)?;
    if public != cert.transport_key {
        return Err(HoldCryptoError::Signature);
    }
    let signature = transport
        .sign(&receipt_signing_bytes(
            hold_id,
            transfer_id,
            file_index,
            root,
        ))
        .map_err(|_| HoldCryptoError::Signature)?;
    let receipt = HoldReceipt {
        version: HOLD_RECEIPT_VERSION,
        cert: cert.clone(),
        signature,
    };
    let bytes = to_cbor(&receipt).map_err(|_| HoldCryptoError::Signature)?;
    if bytes.len() > MAX_RECEIPT_LEN {
        return Err(HoldCryptoError::Signature);
    }
    Ok(ByteBuf(bytes))
}

/// Decodes a stored envelope and checks that it was made for this hold and this
/// receiver by `sender_cert`'s transport key. The caller has already checked that
/// `sender_cert` verifies under the pinned device key of a connected contact.
pub(crate) fn verify_envelope(
    bytes: &[u8],
    hold_id: &HoldId,
    receiver: &DeviceKey,
    sender_cert: &DeviceCert,
) -> Result<HeldHeaderEnvelope, HoldCryptoError> {
    if bytes.len() > MAX_HEADER_LEN {
        return Err(HoldCryptoError::Envelope);
    }
    let env: HeldHeaderEnvelope = from_cbor(bytes).map_err(|_| HoldCryptoError::Envelope)?;
    let plain_len = env.sealed.len().checked_sub(TAG_LEN);
    if env.version != HELD_HEADER_VERSION
        || env.enc.len() != ENC_LEN
        || !plain_len.is_some_and(|n| n > 0 && n.is_multiple_of(HEADER_PAD_BLOCK))
    {
        return Err(HoldCryptoError::Envelope);
    }
    if env.sender_transport_key != sender_cert.transport_key {
        return Err(HoldCryptoError::Signature);
    }
    let signed = header_signing_bytes(hold_id, receiver, &sealed_digest(&env.enc.0, &env.sealed.0));
    verify_transport_signature(&sender_cert.transport_key, &signed, &env.signature)
        .map_err(|_| HoldCryptoError::Signature)?;
    Ok(env)
}

/// Opens a verified envelope with this device's hold secret: the header and the content
/// key of its file. Fails unless the header was sealed to this hold key for exactly
/// this hold, sender, and receiver.
pub(crate) fn open_header(
    env: &HeldHeaderEnvelope,
    hold_secret: &HoldSecret,
    hold_id: &HoldId,
    sender: &DeviceKey,
    receiver: &DeviceKey,
) -> Result<(HeldHeader, ContentKey), HoldCryptoError> {
    let secret = Zeroizing::new(hold_secret.to_bytes());
    let sk =
        <Kem as KemTrait>::PrivateKey::from_bytes(&*secret).map_err(|_| HoldCryptoError::Open)?;
    let enc = <Kem as KemTrait>::EncappedKey::from_bytes(&env.enc.0)
        .map_err(|_| HoldCryptoError::Envelope)?;
    let info = hpke_info(hold_id, sender, receiver);
    let mut ctx = hpke::setup_receiver::<Aead, Kdf, Kem>(&OpModeR::Base, &sk, &enc, &info)
        .map_err(|_| HoldCryptoError::Open)?;
    let padded = Zeroizing::new(
        ctx.open(&env.sealed.0, HOLD_HEADER_AAD)
            .map_err(|_| HoldCryptoError::Open)?,
    );
    let body = unpad_header(&padded).map_err(|_| HoldCryptoError::Header)?;
    let header: HeldHeader = from_cbor(body).map_err(|_| HoldCryptoError::Header)?;
    if header.version != HELD_HEADER_VERSION {
        return Err(HoldCryptoError::Header);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    ctx.export(HOLD_EXPORT_CONTEXT, &mut *key)
        .map_err(|_| HoldCryptoError::Open)?;
    Ok((header, ContentKey(key)))
}

/// Seals and opens the leaves of one held file.
pub(crate) struct LeafCipher(ChaCha20Poly1305);

impl fmt::Debug for LeafCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LeafCipher(<redacted>)")
    }
}

/// Length and last flag of leaf `index`, as bound into its AAD.
fn leaf_shape(layout: &LeafLayout, index: u64) -> Option<(u32, bool)> {
    let len = u32::try_from(layout.leaf_len(index)?).ok()?;
    Some((len, index + 1 == layout.leaf_count()))
}

impl LeafCipher {
    /// Appends sealed leaf `index` (`plain` and its tag) to `out`. The caller has
    /// checked `plain` against the file's manifest, so the same index always seals the
    /// same bytes.
    pub(crate) fn seal(
        &self,
        layout: &LeafLayout,
        index: u64,
        plain: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), HoldCryptoError> {
        let (len, last) = leaf_shape(layout, index).ok_or(HoldCryptoError::Leaf)?;
        if plain.len() != len as usize {
            return Err(HoldCryptoError::Leaf);
        }
        let start = out.len();
        out.extend_from_slice(plain);
        let tag = self
            .0
            .encrypt_inout_detached(
                &leaf_nonce(index).into(),
                &leaf_aad(index, len, last),
                InOutBuf::from(&mut out[start..]),
            )
            .map_err(|_| HoldCryptoError::Seal)?;
        out.extend_from_slice(&tag);
        Ok(())
    }

    /// Opens sealed leaf `index` in place: on success `sealed` holds the plaintext.
    /// Fails for another index, length, file, or key, and for any changed bit.
    pub(crate) fn open(
        &self,
        layout: &LeafLayout,
        index: u64,
        sealed: &mut Vec<u8>,
    ) -> Result<(), HoldCryptoError> {
        let (len, last) = leaf_shape(layout, index).ok_or(HoldCryptoError::Leaf)?;
        if sealed.len() != len as usize + TAG_LEN {
            return Err(HoldCryptoError::Leaf);
        }
        let (body, tag) = sealed.split_at_mut(len as usize);
        let tag: [u8; TAG_LEN] = (&*tag).try_into().map_err(|_| HoldCryptoError::Leaf)?;
        self.0
            .decrypt_inout_detached(
                &leaf_nonce(index).into(),
                &leaf_aad(index, len, last),
                InOutBuf::from(body),
                &tag.into(),
            )
            .map_err(|_| HoldCryptoError::Leaf)?;
        sealed.truncate(len as usize);
        Ok(())
    }
}

fn wrap_cipher(transport: &TransportSecret) -> ChaCha20Poly1305 {
    let seed = Zeroizing::new(transport.to_bytes());
    let key = Zeroizing::new(blake3::derive_key(WRAP_KEY_CONTEXT, &*seed));
    ChaCha20Poly1305::new((&*key).into())
}

fn wrap_aad(transfer: &TransferId, file_index: u32, hold_id: &HoldId) -> Vec<u8> {
    let mut aad = Vec::with_capacity(WRAP_AAD_DOMAIN.len() + 16 + 4 + 16);
    aad.extend_from_slice(WRAP_AAD_DOMAIN);
    aad.extend_from_slice(transfer.as_bytes());
    aad.extend_from_slice(&file_index.to_be_bytes());
    aad.extend_from_slice(hold_id.as_bytes());
    aad
}

/// Wraps a content key for the sender's state file: `nonce (12) || ciphertext (32) ||
/// tag (16)` under a key derived from the transport secret (which the platform keeps
/// encrypted at rest), bound to the transfer, the file, and the hold.
pub(crate) fn wrap_content_key(
    transport: &TransportSecret,
    transfer: &TransferId,
    file_index: u32,
    hold_id: &HoldId,
    key: &ContentKey,
) -> Result<Vec<u8>, HoldCryptoError> {
    let mut nonce = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| HoldCryptoError::Random)?;
    let mut out = Vec::with_capacity(WRAPPED_KEY_LEN);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&*key.0);
    let tag = wrap_cipher(transport)
        .encrypt_inout_detached(
            &nonce.into(),
            &wrap_aad(transfer, file_index, hold_id),
            InOutBuf::from(&mut out[12..]),
        )
        .map_err(|_| HoldCryptoError::Seal)?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Inverse of [`wrap_content_key`].
pub(crate) fn unwrap_content_key(
    transport: &TransportSecret,
    transfer: &TransferId,
    file_index: u32,
    hold_id: &HoldId,
    wrapped: &[u8],
) -> Result<ContentKey, HoldCryptoError> {
    if wrapped.len() != WRAPPED_KEY_LEN {
        return Err(HoldCryptoError::Wrap);
    }
    let nonce: [u8; 12] = wrapped[..12]
        .try_into()
        .map_err(|_| HoldCryptoError::Wrap)?;
    let tag: [u8; TAG_LEN] = wrapped[44..]
        .try_into()
        .map_err(|_| HoldCryptoError::Wrap)?;
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&wrapped[12..44]);
    wrap_cipher(transport)
        .decrypt_inout_detached(
            &nonce.into(),
            &wrap_aad(transfer, file_index, hold_id),
            InOutBuf::from(&mut key[..]),
            &tag.into(),
        )
        .map_err(|_| HoldCryptoError::Wrap)?;
    Ok(ContentKey(key))
}

/// `BLAKE3(sealed header)`, kept in the sender's state to recognise the stored copy.
pub(crate) fn digest(bytes: &[u8]) -> Hash {
    Hash(*blake3::hash(bytes).as_bytes())
}

#[cfg(test)]
mod tests {
    use synk_proto::chunking::LEAF_LOG2_V1;
    use synk_proto::peer::{FileEntry, Note};

    use super::*;
    use crate::identity::{LocalIdentity, SoftwareDeviceSigner};

    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    /// Hands out fixed bytes: the `ikmE` of a test vector.
    struct FixedRng(Vec<u8>);

    impl TryRng for FixedRng {
        type Error = Infallible;
        fn try_next_u32(&mut self) -> Result<u32, Infallible> {
            panic!("the KEM asks for bytes only")
        }
        fn try_next_u64(&mut self) -> Result<u64, Infallible> {
            panic!("the KEM asks for bytes only")
        }
        fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
            assert_eq!(dst.len(), self.0.len(), "one draw of Nsk bytes");
            dst.copy_from_slice(&self.0);
            self.0.clear();
            Ok(())
        }
    }
    impl TryCryptoRng for FixedRng {}

    // RFC 9180, Appendix A.2.1: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256,
    // ChaCha20Poly1305, base mode. Values copied from
    // https://www.rfc-editor.org/rfc/rfc9180.txt (fetched 2026-11-14).
    const INFO: &str = "4f6465206f6e2061204772656369616e2055726e";
    const IKM_E: &str = "909a9b35d3dc4713a5e72a4da274b55d3d3821a37e5d099e74a647db583a904b";
    const IKM_R: &str = "1ac01f181fdf9f352797655161c58b75c656a6cc2716dcb66372da835542e1df";
    const PK_RM: &str = "4310ee97d88cc1f088a5576c77ab0cf5c3ac797f3d95139c6c84b5429c59662a";
    const SK_RM: &str = "8057991eef8f1f1af18f4a9491d16a1ce333f695d4db8e38da75975c4478e0fb";
    const ENC: &str = "1afa08d3dec047a643885163f1180476fa7ddb54c6a8029ea33f95796bf2ac4a";
    const PT: &str = "4265617574792069732074727574682c20747275746820626561757479";
    /// (sequence number, aad, ct)
    const ENCRYPTIONS: [(u64, &str, &str); 6] = [
        (
            0,
            "436f756e742d30",
            "1c5250d8034ec2b784ba2cfd69dbdb8af406cfe3ff938e131f0def8c8b60b4db21993c62ce81883d2dd1b51a28",
        ),
        (
            1,
            "436f756e742d31",
            "6b53c051e4199c518de79594e1c4ab18b96f081549d45ce015be002090bb119e85285337cc95ba5f59992dc98c",
        ),
        (
            2,
            "436f756e742d32",
            "71146bd6795ccc9c49ce25dda112a48f202ad220559502cef1f34271e0cb4b02b4f10ecac6f48c32f878fae86b",
        ),
        (
            4,
            "436f756e742d34",
            "63357a2aa291f5a4e5f27db6baa2af8cf77427c7c1a909e0b37214dd47db122bb153495ff0b02e9e54a50dbe16",
        ),
        (
            255,
            "436f756e742d323535",
            "18ab939d63ddec9f6ac2b60d61d36a7375d2070c9b683861110757062c52b8880a5f6b3936da9cd6c23ef2a95c",
        ),
        (
            256,
            "436f756e742d323536",
            "7a4a13e9ef23978e2c520fd4d2e757514ae160cd0cd05e556ef692370ca53076214c0c40d4c728d6ed9e727a5b",
        ),
    ];
    /// (exporter_context, exported_value), L = 32
    const EXPORTS: [(&str, &str); 3] = [
        (
            "",
            "4bbd6243b8bb54cec311fac9df81841b6fd61f56538a775e7c80a9f40160606e",
        ),
        (
            "00",
            "8c1df14732580e5501b00f82b10a1647b40713191b7c1240ac80e2b68808ba69",
        ),
        (
            "54657374436f6e74657874",
            "5acb09211139c43b3090489a9da433e8a30ee7188ba8b0a9a1ccf0c229283e53",
        ),
    ];

    #[test]
    fn rfc9180_a2_1_sender_matches_the_vectors() {
        let (_, pk) = Kem::derive_keypair(&unhex(IKM_R));
        assert_eq!(pk.to_bytes().as_slice(), unhex(PK_RM).as_slice());
        let mut rng = FixedRng(unhex(IKM_E));
        let (enc, mut ctx) = hpke::setup_sender_with_rng::<Aead, Kdf, Kem>(
            &OpModeS::Base,
            &pk,
            &unhex(INFO),
            &mut rng,
        )
        .expect("setup");
        assert_eq!(enc.to_bytes().as_slice(), unhex(ENC).as_slice());
        let pt = unhex(PT);
        let mut seq = 0u64;
        for (want_seq, aad, ct) in ENCRYPTIONS {
            // The context counts sealed messages; fill the gaps of the vector list.
            while seq < want_seq {
                ctx.seal(b"filler", b"").expect("seal");
                seq += 1;
            }
            let sealed = ctx.seal(&pt, &unhex(aad)).expect("seal");
            seq += 1;
            assert_eq!(sealed, unhex(ct), "sequence number {want_seq}");
        }
        for (context, value) in EXPORTS {
            let mut out = [0u8; 32];
            ctx.export(&unhex(context), &mut out).expect("export");
            assert_eq!(out.as_slice(), unhex(value).as_slice());
        }
    }

    #[test]
    fn rfc9180_a2_1_receiver_matches_the_vectors() {
        let sk = <Kem as KemTrait>::PrivateKey::from_bytes(&unhex(SK_RM)).expect("skRm");
        assert_eq!(
            Kem::sk_to_pk(&sk).to_bytes().as_slice(),
            unhex(PK_RM).as_slice()
        );
        let enc = <Kem as KemTrait>::EncappedKey::from_bytes(&unhex(ENC)).expect("enc");
        let mut ctx =
            hpke::setup_receiver::<Aead, Kdf, Kem>(&OpModeR::Base, &sk, &enc, &unhex(INFO))
                .expect("setup");
        for (seq, aad, ct) in &ENCRYPTIONS[..3] {
            let opened = ctx.open(&unhex(ct), &unhex(aad)).expect("opens");
            assert_eq!(opened, unhex(PT), "sequence number {seq}");
        }
        // Sequence 4's ciphertext does not open at sequence 3.
        assert!(
            ctx.open(&unhex(ENCRYPTIONS[3].2), &unhex(ENCRYPTIONS[3].1))
                .is_err()
        );
        for (context, value) in EXPORTS {
            let mut out = [0u8; 32];
            ctx.export(&unhex(context), &mut out).expect("export");
            assert_eq!(out.as_slice(), unhex(value).as_slice());
        }
    }

    /// The engine's hold secret and hpke agree on the public key (same clamping).
    #[test]
    fn hold_keys_agree_with_hpke() {
        let secret = HoldSecret::from_bytes(unhex(SK_RM).try_into().expect("32"));
        assert_eq!(secret.public().as_bytes().as_slice(), unhex(PK_RM));
        for _ in 0..8 {
            let s = HoldSecret::generate().expect("secret");
            let sk = <Kem as KemTrait>::PrivateKey::from_bytes(&s.to_bytes()).expect("sk");
            assert_eq!(
                Kem::sk_to_pk(&sk).to_bytes().as_slice(),
                s.public().as_bytes()
            );
        }
    }

    struct Party {
        id: LocalIdentity,
        hold: HoldSecret,
    }

    fn party() -> Party {
        let signer = SoftwareDeviceSigner::generate().expect("signer");
        let hold = HoldSecret::generate().expect("hold");
        let id = LocalIdentity::certify(
            &signer,
            TransportSecret::generate().expect("transport"),
            &hold,
            1,
            1_763_000_000,
        )
        .expect("certify");
        Party { id, hold }
    }

    fn header(name: &str, note: Option<&str>, size: u64) -> HeldHeader {
        let layout = LeafLayout::new(size, LEAF_LOG2_V1).expect("layout");
        HeldHeader {
            version: HELD_HEADER_VERSION,
            transfer_id: TransferId([9; 16]),
            file_index: 2,
            file_count: 5,
            file: FileEntry {
                name: name.into(),
                size,
                root: Hash([3; 32]),
                leaf_log2: LEAF_LOG2_V1,
                modified_at: Some(7),
            },
            note: note.map(|n| Note::new(n.to_string()).expect("note")),
            album: None,
            sent_at: 1_763_000_123,
            manifest: ByteBuf(vec![5; layout.manifest_len() as usize]),
        }
    }

    #[test]
    fn receipts_are_signed_by_the_receiver_and_verify_only_for_their_file() {
        use synk_proto::verify::{ReceiptError, verify_hold_receipt};
        let r = party();
        let (h, t, root) = (HoldId([1; 16]), TransferId([2; 16]), Hash([3; 32]));
        let dk = r.id.device_key();
        let receipt =
            sign_receipt(r.id.transport_secret(), r.id.cert(), &h, &t, 4, &root).expect("signs");
        let check =
            |bytes: Option<&[u8]>, f: u32| verify_hold_receipt(bytes, &dk, 1, &h, &t, f, &root);
        assert_eq!(check(Some(&receipt.0), 4), Ok(()));
        // Deterministic (Ed25519): the same receipt every time.
        let again =
            sign_receipt(r.id.transport_secret(), r.id.cert(), &h, &t, 4, &root).expect("signs");
        assert_eq!(receipt, again);
        assert_eq!(check(Some(&receipt.0), 5), Err(ReceiptError::Signature));
        assert_eq!(check(None, 4), Err(ReceiptError::Missing));
        // Under another device's pin it is not the receiver's.
        let other = party();
        assert_eq!(
            verify_hold_receipt(
                Some(&receipt.0),
                &other.id.device_key(),
                1,
                &h,
                &t,
                4,
                &root
            ),
            Err(ReceiptError::Cert)
        );
        // A transport secret the certificate does not certify cannot sign one.
        assert!(sign_receipt(other.id.transport_secret(), r.id.cert(), &h, &t, 4, &root).is_err());
    }

    /// Seals, signs, and returns the stored envelope and the content key.
    fn make(s: &Party, r: &Party, hold_id: &HoldId, h: &HeldHeader) -> (Vec<u8>, ContentKey) {
        let sealed = seal_header(
            h,
            hold_id,
            &s.id.device_key(),
            &r.id.device_key(),
            &r.id.cert().hold_key,
        )
        .expect("seal");
        let key = sealed.content_key.clone();
        let env = sign_envelope(
            s.id.transport_secret(),
            hold_id,
            &r.id.device_key(),
            &sealed.enc,
            sealed.sealed,
        )
        .expect("sign");
        (env, key)
    }

    fn open(
        s: &Party,
        r: &Party,
        hold_id: &HoldId,
        env: &[u8],
    ) -> Result<(HeldHeader, ContentKey), HoldCryptoError> {
        let e = verify_envelope(env, hold_id, &r.id.device_key(), s.id.cert())?;
        open_header(&e, &r.hold, hold_id, &s.id.device_key(), &r.id.device_key())
    }

    #[test]
    fn header_round_trips_and_lengths_are_known_in_advance() {
        let (s, r) = (party(), party());
        let id = HoldId([1; 16]);
        for size in [0u64, 1, 300_000, 77_777_777] {
            let h = header("holiday.mov", Some("see you soon"), size);
            let (env, key) = make(&s, &r, &id, &h);
            assert_eq!(
                env.len(),
                envelope_len(sealed_len(&h).expect("len")).expect("len"),
                "size {size}"
            );
            let (opened, opened_key) = open(&s, &r, &id, &env).expect("opens");
            assert_eq!(opened, h);
            assert_eq!(*opened_key.0, *key.0);
        }
    }

    #[test]
    fn padding_hides_name_and_note_lengths() {
        let short = header("a", None, 10);
        let long = header(&"n".repeat(200), Some(&"x".repeat(400)), 10);
        assert_eq!(
            sealed_len(&short).expect("len"),
            sealed_len(&long).expect("len")
        );
        assert_eq!(sealed_len(&short).expect("len"), HEADER_PAD_BLOCK + TAG_LEN);
        // Neither appears in the stored bytes.
        let (s, r) = (party(), party());
        let (env, _) = make(
            &s,
            &r,
            &HoldId([1; 16]),
            &header("secret-name.txt", Some("secret note"), 10),
        );
        let hay = String::from_utf8_lossy(&env).into_owned();
        assert!(!hay.contains("secret-name") && !hay.contains("secret note"));
    }

    #[test]
    fn two_seals_of_one_header_share_nothing() {
        let (s, r) = (party(), party());
        let h = header("a", None, 10);
        let id = HoldId([1; 16]);
        let (a, ka) = make(&s, &r, &id, &h);
        let (b, kb) = make(&s, &r, &id, &h);
        assert_ne!(a, b);
        assert_ne!(*ka.0, *kb.0);
    }

    #[test]
    fn wrong_recipient_key_does_not_open() {
        let (s, r, other) = (party(), party(), party());
        let id = HoldId([1; 16]);
        let (env, _) = make(&s, &r, &id, &header("a", None, 10));
        let e = verify_envelope(&env, &id, &r.id.device_key(), s.id.cert()).expect("signed");
        let opened = open_header(&e, &other.hold, &id, &s.id.device_key(), &r.id.device_key());
        assert_eq!(opened.err(), Some(HoldCryptoError::Open));
    }

    #[test]
    fn tampered_header_is_rejected_by_signature_and_by_hpke() {
        let (s, r) = (party(), party());
        let id = HoldId([1; 16]);
        let (env, _) = make(&s, &r, &id, &header("a", None, 10));
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        // Any changed bit of the stored object: the signature fails.
        for at in [10, env.len() / 2, env.len() - 70] {
            let mut bad = env.clone();
            bad[at] ^= 1;
            assert!(
                verify_envelope(&bad, &id, &r.id.device_key(), s.id.cert()).is_err(),
                "byte {at}"
            );
        }
        // Even with the signature check skipped, a changed ciphertext does not open.
        decoded.sealed.0[100] ^= 1;
        let opened = open_header(
            &decoded,
            &r.hold,
            &id,
            &s.id.device_key(),
            &r.id.device_key(),
        );
        assert_eq!(opened.err(), Some(HoldCryptoError::Open));
        // A changed `enc` neither.
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        decoded.enc.0[0] ^= 1;
        assert!(
            open_header(
                &decoded,
                &r.hold,
                &id,
                &s.id.device_key(),
                &r.id.device_key()
            )
            .is_err()
        );
    }

    #[test]
    fn header_is_bound_to_hold_sender_and_receiver() {
        let (s, r, third) = (party(), party(), party());
        let id = HoldId([1; 16]);
        let (env, _) = make(&s, &r, &id, &header("a", None, 10));
        // Served under another hold id (an old header replayed as a new hold).
        let other = HoldId([2; 16]);
        assert_eq!(
            verify_envelope(&env, &other, &r.id.device_key(), s.id.cert()).err(),
            Some(HoldCryptoError::Signature)
        );
        let e = verify_envelope(&env, &id, &r.id.device_key(), s.id.cert()).expect("signed");
        assert_eq!(
            open_header(&e, &r.hold, &other, &s.id.device_key(), &r.id.device_key()).err(),
            Some(HoldCryptoError::Open)
        );
        // Claimed to come from another contact.
        assert_eq!(
            verify_envelope(&env, &id, &r.id.device_key(), third.id.cert()).err(),
            Some(HoldCryptoError::Signature)
        );
        assert_eq!(
            open_header(&e, &r.hold, &id, &third.id.device_key(), &r.id.device_key()).err(),
            Some(HoldCryptoError::Open)
        );
        // Made for another receiver.
        assert_eq!(
            verify_envelope(&env, &id, &third.id.device_key(), s.id.cert()).err(),
            Some(HoldCryptoError::Signature)
        );
    }

    #[test]
    fn wrong_sender_signature_is_rejected() {
        let (s, r, forger) = (party(), party(), party());
        let id = HoldId([1; 16]);
        let h = header("a", None, 10);
        // The forger seals for the receiver, naming the real sender in the HPKE info,
        // and signs with its own transport key.
        let sealed = seal_header(
            &h,
            &id,
            &s.id.device_key(),
            &r.id.device_key(),
            &r.id.cert().hold_key,
        )
        .expect("seal");
        let env = sign_envelope(
            forger.id.transport_secret(),
            &id,
            &r.id.device_key(),
            &sealed.enc,
            sealed.sealed,
        )
        .expect("sign");
        assert_eq!(
            verify_envelope(&env, &id, &r.id.device_key(), s.id.cert()).err(),
            Some(HoldCryptoError::Signature)
        );
        // The same envelope with the sender's key written in: the signature is wrong.
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        decoded.sender_transport_key = s.id.cert().transport_key;
        let env = to_cbor(&decoded).expect("encodes");
        assert_eq!(
            verify_envelope(&env, &id, &r.id.device_key(), s.id.cert()).err(),
            Some(HoldCryptoError::Signature)
        );
    }

    #[test]
    fn malformed_envelopes_are_refused() {
        let (s, r) = (party(), party());
        let id = HoldId([1; 16]);
        let (env, _) = make(&s, &r, &id, &header("a", None, 10));
        let me = r.id.device_key();
        assert_eq!(
            verify_envelope(&env[..env.len() - 1], &id, &me, s.id.cert()).err(),
            Some(HoldCryptoError::Envelope)
        );
        assert!(verify_envelope(b"", &id, &me, s.id.cert()).is_err());
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        decoded.version = 2;
        let v2 = to_cbor(&decoded).expect("encodes");
        assert_eq!(
            verify_envelope(&v2, &id, &me, s.id.cert()).err(),
            Some(HoldCryptoError::Envelope)
        );
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        decoded.enc.0.push(0);
        let long_enc = to_cbor(&decoded).expect("encodes");
        assert_eq!(
            verify_envelope(&long_enc, &id, &me, s.id.cert()).err(),
            Some(HoldCryptoError::Envelope)
        );
        let mut decoded: HeldHeaderEnvelope = from_cbor(&env).expect("decodes");
        decoded.sealed.0.truncate(100);
        let short = to_cbor(&decoded).expect("encodes");
        assert_eq!(
            verify_envelope(&short, &id, &me, s.id.cert()).err(),
            Some(HoldCryptoError::Envelope)
        );
        let big = vec![0u8; MAX_HEADER_LEN + 1];
        assert_eq!(
            verify_envelope(&big, &id, &me, s.id.cert()).err(),
            Some(HoldCryptoError::Envelope)
        );
    }

    #[test]
    fn small_order_hold_keys_are_refused() {
        let (s, r) = (party(), party());
        let sealed = seal_header(
            &header("a", None, 10),
            &HoldId([1; 16]),
            &s.id.device_key(),
            &r.id.device_key(),
            &HoldKey([0; 32]),
        );
        assert_eq!(sealed.err(), Some(HoldCryptoError::RecipientKey));
    }

    fn leaf(layout: &LeafLayout, index: u64, seed: u8) -> Vec<u8> {
        let len = layout.leaf_len(index).expect("leaf") as usize;
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    #[test]
    fn leaves_round_trip_and_sealing_is_deterministic() {
        let key = ContentKey::from_bytes([7; 32]);
        let cipher = key.cipher();
        let leaf_size = 1u64 << LEAF_LOG2_V1;
        for size in [1, leaf_size, leaf_size + 1, 3 * leaf_size + 17] {
            let layout = LeafLayout::new(size, LEAF_LOG2_V1).expect("layout");
            let mut segment = Vec::new();
            for i in 0..layout.leaf_count() {
                cipher
                    .seal(&layout, i, &leaf(&layout, i, 1), &mut segment)
                    .expect("seal");
            }
            assert_eq!(segment.len() as u64, layout.held_total_len());
            for i in 0..layout.leaf_count() {
                let (_, r) = layout.held_leaf_range(i).expect("range");
                let mut sealed = segment[r.start as usize..r.end as usize].to_vec();
                // Sealed twice: the same bytes (a crash never makes a second version).
                let mut again = Vec::new();
                cipher
                    .seal(&layout, i, &leaf(&layout, i, 1), &mut again)
                    .expect("seal");
                assert_eq!(again, sealed);
                cipher.open(&layout, i, &mut sealed).expect("opens");
                assert_eq!(sealed, leaf(&layout, i, 1));
            }
        }
    }

    #[test]
    fn tampered_swapped_truncated_and_foreign_leaves_are_rejected() {
        let leaf_size = 1u64 << LEAF_LOG2_V1;
        let layout = LeafLayout::new(2 * leaf_size + 100, LEAF_LOG2_V1).expect("layout");
        let cipher = ContentKey::from_bytes([7; 32]).cipher();
        let sealed = |i: u64| {
            let mut out = Vec::new();
            cipher
                .seal(&layout, i, &leaf(&layout, i, 1), &mut out)
                .expect("seal");
            out
        };
        // Tampered: any bit of body or tag.
        for at in [0usize, 1000, leaf_size as usize, leaf_size as usize + 15] {
            let mut s = sealed(0);
            s[at] ^= 0x80;
            assert_eq!(
                cipher.open(&layout, 0, &mut s).err(),
                Some(HoldCryptoError::Leaf)
            );
        }
        // Swapped: leaf 1's bytes served as leaf 0 (same length).
        let mut s = sealed(1);
        assert_eq!(
            cipher.open(&layout, 0, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        // Truncated last leaf: shorter bytes are refused before the cipher runs, and a
        // file whose last leaf was cut (a shorter layout) does not open either.
        let mut s = sealed(2);
        s.truncate(60);
        assert_eq!(
            cipher.open(&layout, 2, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        let cut = LeafLayout::new(2 * leaf_size + 44, LEAF_LOG2_V1).expect("layout");
        let mut s = sealed(2);
        s.drain(44..100);
        assert_eq!(s.len(), 44 + TAG_LEN);
        assert_eq!(
            cipher.open(&cut, 2, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        // Extended: a full leaf where the file says the last, short one is.
        let longer = LeafLayout::new(3 * leaf_size, LEAF_LOG2_V1).expect("layout");
        let mut s = sealed(1);
        assert_eq!(
            cipher.open(&longer, 2, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        // A middle leaf presented as the last leaf of a shorter file (last flag).
        let two = LeafLayout::new(2 * leaf_size, LEAF_LOG2_V1).expect("layout");
        let mut s = sealed(1);
        assert_eq!(
            cipher.open(&two, 1, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        // Moved between files: same index and length, another file's content key.
        let other = ContentKey::from_bytes([8; 32]).cipher();
        let mut s = sealed(0);
        assert_eq!(
            other.open(&layout, 0, &mut s).err(),
            Some(HoldCryptoError::Leaf)
        );
        // Out of range, and a wrong plaintext length when sealing.
        let mut s = sealed(0);
        assert!(cipher.open(&layout, 3, &mut s).is_err());
        assert!(
            cipher
                .seal(&layout, 0, &[1, 2, 3], &mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn leaves_of_two_holds_of_one_file_do_not_mix() {
        // Two uploads of the same file (two holds): different content keys.
        let (s, r) = (party(), party());
        let h = header("a", None, 1000);
        let (_, k1) = make(&s, &r, &HoldId([1; 16]), &h);
        let (_, k2) = make(&s, &r, &HoldId([2; 16]), &h);
        let layout = LeafLayout::new(1000, LEAF_LOG2_V1).expect("layout");
        let mut sealed = Vec::new();
        k1.cipher()
            .seal(&layout, 0, &leaf(&layout, 0, 1), &mut sealed)
            .expect("seal");
        assert!(k2.cipher().open(&layout, 0, &mut sealed.clone()).is_err());
        k1.cipher().open(&layout, 0, &mut sealed).expect("opens");
    }

    #[test]
    fn content_keys_wrap_for_this_device_transfer_file_and_hold_only() {
        let (a, b) = (party(), party());
        let key = ContentKey::from_bytes([0x42; 32]);
        let (t, h) = (TransferId([1; 16]), HoldId([2; 16]));
        let secret = a.id.transport_secret();
        let wrapped = wrap_content_key(secret, &t, 3, &h, &key).expect("wrap");
        assert_eq!(wrapped.len(), WRAPPED_KEY_LEN);
        assert!(!wrapped.windows(8).any(|w| w == [0x42; 8]));
        let back = unwrap_content_key(secret, &t, 3, &h, &wrapped).expect("unwraps");
        assert_eq!(*back.0, *key.0);
        let wrong = HoldCryptoError::Wrap;
        let other = b.id.transport_secret();
        assert_eq!(
            unwrap_content_key(other, &t, 3, &h, &wrapped).err(),
            Some(wrong)
        );
        assert_eq!(
            unwrap_content_key(secret, &t, 4, &h, &wrapped).err(),
            Some(wrong)
        );
        assert_eq!(
            unwrap_content_key(secret, &TransferId([9; 16]), 3, &h, &wrapped).err(),
            Some(wrong)
        );
        assert_eq!(
            unwrap_content_key(secret, &t, 3, &HoldId([9; 16]), &wrapped).err(),
            Some(wrong)
        );
        let mut bad = wrapped.clone();
        bad[20] ^= 1;
        assert_eq!(
            unwrap_content_key(secret, &t, 3, &h, &bad).err(),
            Some(wrong)
        );
        assert!(unwrap_content_key(secret, &t, 3, &h, &wrapped[..40]).is_err());
        // Two wraps of one key differ (random nonce).
        assert_ne!(
            wrapped,
            wrap_content_key(secret, &t, 3, &h, &key).expect("wrap")
        );
    }

    #[test]
    fn secrets_are_not_printed() {
        let key = ContentKey::from_bytes([0xab; 32]);
        assert_eq!(format!("{key:?}"), "ContentKey(<redacted>)");
        assert_eq!(format!("{:?}", key.cipher()), "LeafCipher(<redacted>)");
        let (s, r) = (party(), party());
        let sealed = seal_header(
            &header("a", None, 10),
            &HoldId([1; 16]),
            &s.id.device_key(),
            &r.id.device_key(),
            &r.id.cert().hold_key,
        )
        .expect("seal");
        assert!(format!("{sealed:?}").starts_with("SealedHeader("));
        for e in [
            HoldCryptoError::Open,
            HoldCryptoError::Leaf,
            HoldCryptoError::Wrap,
            HoldCryptoError::Signature,
        ] {
            assert!(!e.to_string().is_empty());
        }
    }
}
