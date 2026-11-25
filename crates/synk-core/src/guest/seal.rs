//! Keys, sealing and the keyed check of guest receive (`docs/PROTOCOL.md` §13.4).
//!
//! All primitives come from reviewed crates (`blake3` derive/keyed hash, RustCrypto
//! `chacha20poly1305`, `ring` randomness); only the composition is ours.
//!
//! Clarifications of §13.4 made here, because the text leaves them open (see PROTOCOL
//! §13.4 as updated):
//! - the manifest is sealed under the manifest key with AAD file index `u32::MAX`,
//!   chunk index 0, last 1;
//! - the file root sent to `finish` is sealed under the session key with chunk index
//!   `u64::MAX` and last 1, so it cannot be taken for a chunk;
//! - the keyed check tag covers `method || path || counter (u64 BE) || BLAKE3(body)`, and
//!   an answer's check is `keyed_hash(auth_key, "resp" || counter (u64 BE) || body)`,
//!   sent as base64url in the `X-Synk-Mac` header.

use chacha20poly1305::aead::Aead as _;
use chacha20poly1305::{AeadInOut, KeyInit, XChaCha20Poly1305, XNonce};
use ring::rand::{SecureRandom, SystemRandom};
use synk_proto::guest::{GuestBatchId, GuestKey};
use zeroize::Zeroizing;

/// Nonce bytes in front of every sealed message.
pub const NONCE_LEN: usize = 24;
/// Poly1305 tag bytes at the end of every sealed message.
pub const TAG_LEN: usize = 16;

const AAD_PREFIX: &[u8] = b"synk/guest/v1";

/// The three keys of one batch.
pub struct BatchKeys {
    session: Zeroizing<[u8; 32]>,
    manifest: Zeroizing<[u8; 32]>,
    auth: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for BatchKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BatchKeys(<redacted>)")
    }
}

impl BatchKeys {
    /// Derives the keys of `batch_id` from the link key (§13.4).
    pub fn derive(link_key: &GuestKey, batch_id: &GuestBatchId) -> Self {
        let mut material = Zeroizing::new(Vec::with_capacity(48));
        material.extend_from_slice(link_key.as_bytes());
        material.extend_from_slice(batch_id.as_bytes());
        Self {
            session: Zeroizing::new(blake3::derive_key("synk guest v1 session", &material)),
            manifest: Zeroizing::new(blake3::derive_key("synk guest v1 manifest", &material)),
            auth: Zeroizing::new(blake3::derive_key("synk guest v1 auth", &material)),
        }
    }

    /// Opens the sealed manifest.
    pub fn open_manifest(&self, batch_id: &GuestBatchId, sealed: &[u8]) -> Option<Vec<u8>> {
        open(&self.manifest, &aad(batch_id, u32::MAX, 0, true), sealed)
    }

    /// Opens sealed chunk `index` of file `file`.
    pub fn open_chunk(
        &self,
        batch_id: &GuestBatchId,
        file: u32,
        index: u64,
        last: bool,
        sealed: &[u8],
    ) -> Option<Vec<u8>> {
        open(&self.session, &aad(batch_id, file, index, last), sealed)
    }

    /// Opens the sealed file root of `finish`.
    pub fn open_root(&self, batch_id: &GuestBatchId, file: u32, sealed: &[u8]) -> Option<[u8; 32]> {
        let plain = open(&self.session, &aad(batch_id, file, u64::MAX, true), sealed)?;
        plain.try_into().ok()
    }

    /// The expected tag of a request (§13.4 keyed check).
    pub fn request_tag(&self, method: &str, path: &str, counter: u64, body: &[u8]) -> [u8; 32] {
        let mut h = blake3::Hasher::new_keyed(&self.auth);
        h.update(method.as_bytes());
        h.update(path.as_bytes());
        h.update(&counter.to_be_bytes());
        h.update(blake3::hash(body).as_bytes());
        *h.finalize().as_bytes()
    }

    /// Checks a request's tag in constant time.
    pub fn verify_request(
        &self,
        method: &str,
        path: &str,
        counter: u64,
        tag: &[u8],
        body: &[u8],
    ) -> bool {
        let expected = self.request_tag(method, path, counter, body);
        // `blake3::Hash` compares in constant time.
        <[u8; 32]>::try_from(tag)
            .is_ok_and(|t| blake3::Hash::from_bytes(t) == blake3::Hash::from_bytes(expected))
    }

    /// The check of an answer to the request with `counter`.
    pub fn response_mac(&self, counter: u64, body: &[u8]) -> [u8; 32] {
        let mut h = blake3::Hasher::new_keyed(&self.auth);
        h.update(b"resp");
        h.update(&counter.to_be_bytes());
        h.update(body);
        *h.finalize().as_bytes()
    }
}

/// AAD of one sealed message (§13.4).
pub fn aad(batch_id: &GuestBatchId, file: u32, index: u64, last: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(AAD_PREFIX.len() + 16 + 4 + 8 + 1);
    v.extend_from_slice(AAD_PREFIX);
    v.extend_from_slice(batch_id.as_bytes());
    v.extend_from_slice(&file.to_be_bytes());
    v.extend_from_slice(&index.to_be_bytes());
    v.push(u8::from(last));
    v
}

/// Opens `nonce || ciphertext || tag`. `None` for a short message or a failed tag.
pub fn open(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < NONCE_LEN + TAG_LEN {
        return None;
    }
    let (nonce, rest) = sealed.split_at(NONCE_LEN);
    let nonce = XNonce::try_from(nonce).ok()?;
    let mut buf = rest.to_vec();
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher.decrypt_in_place(&nonce, aad, &mut buf).ok()?;
    Some(buf)
}

/// Seals `plain` with a fresh random nonce: `nonce || ciphertext || tag`. Used by tests
/// and by anything that plays the page's part.
pub fn seal(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let sealed = cipher
        .encrypt(
            &XNonce::from(nonce),
            chacha20poly1305::aead::Payload { msg: plain, aad },
        )
        .ok()?;
    let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Some(out)
}

/// Test helpers that play the page's part of §13.4.
#[cfg(test)]
impl BatchKeys {
    pub(crate) fn seal_manifest(&self, batch_id: &GuestBatchId, plain: &[u8]) -> Vec<u8> {
        seal(&self.manifest, &aad(batch_id, u32::MAX, 0, true), plain).expect("seals")
    }
    pub(crate) fn seal_chunk(
        &self,
        batch_id: &GuestBatchId,
        file: u32,
        index: u64,
        last: bool,
        plain: &[u8],
    ) -> Vec<u8> {
        seal(&self.session, &aad(batch_id, file, index, last), plain).expect("seals")
    }
    pub(crate) fn seal_root(&self, batch_id: &GuestBatchId, file: u32, root: &[u8; 32]) -> Vec<u8> {
        seal(&self.session, &aad(batch_id, file, u64::MAX, true), root).expect("seals")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trips_and_binds_every_aad_field() {
        let keys = BatchKeys::derive(&GuestKey([1; 32]), &GuestBatchId([2; 16]));
        let id = GuestBatchId([2; 16]);
        let sealed = keys.seal_chunk(&id, 3, 4, false, b"hello");
        assert_eq!(sealed.len(), NONCE_LEN + 5 + TAG_LEN);
        assert_eq!(
            keys.open_chunk(&id, 3, 4, false, &sealed).as_deref(),
            Some(&b"hello"[..])
        );
        assert!(
            keys.open_chunk(&id, 3, 4, true, &sealed).is_none(),
            "last flag"
        );
        assert!(
            keys.open_chunk(&id, 3, 5, false, &sealed).is_none(),
            "chunk index"
        );
        assert!(
            keys.open_chunk(&id, 2, 4, false, &sealed).is_none(),
            "file index"
        );
        assert!(
            keys.open_chunk(&GuestBatchId([9; 16]), 3, 4, false, &sealed)
                .is_none()
        );
        let other = BatchKeys::derive(&GuestKey([8; 32]), &id);
        assert!(other.open_chunk(&id, 3, 4, false, &sealed).is_none(), "key");
        let mut bad = sealed.clone();
        bad[NONCE_LEN] ^= 1;
        assert!(
            keys.open_chunk(&id, 3, 4, false, &bad).is_none(),
            "tampered"
        );
        assert!(
            keys.open_chunk(&id, 3, 4, false, &sealed[..10]).is_none(),
            "short"
        );
    }

    #[test]
    fn nonces_are_fresh_and_keys_are_separate() {
        let keys = BatchKeys::derive(&GuestKey([1; 32]), &GuestBatchId([2; 16]));
        let id = GuestBatchId([2; 16]);
        let a = keys.seal_chunk(&id, 0, 0, true, b"x");
        let b = keys.seal_chunk(&id, 0, 0, true, b"x");
        assert_ne!(a[..NONCE_LEN], b[..NONCE_LEN]);
        // The manifest key is not the session key.
        let m = keys.seal_manifest(&id, b"x");
        assert!(keys.open_chunk(&id, u32::MAX, 0, true, &m).is_none());
        // The root is bound to chunk index u64::MAX, which no file has.
        let r = keys.seal_root(&id, 0, &[7; 32]);
        assert_eq!(keys.open_root(&id, 0, &r), Some([7; 32]));
        assert!(keys.open_root(&id, 1, &r).is_none());
    }

    #[test]
    fn request_tag_covers_method_path_counter_and_body() {
        let keys = BatchKeys::derive(&GuestKey([1; 32]), &GuestBatchId([2; 16]));
        let t = keys.request_tag("PUT", "/g/a/b", 5, b"body");
        assert!(keys.verify_request("PUT", "/g/a/b", 5, &t, b"body"));
        assert!(!keys.verify_request("POST", "/g/a/b", 5, &t, b"body"));
        assert!(!keys.verify_request("PUT", "/g/a/c", 5, &t, b"body"));
        assert!(!keys.verify_request("PUT", "/g/a/b", 6, &t, b"body"));
        assert!(!keys.verify_request("PUT", "/g/a/b", 5, &t, b"bodY"));
        assert!(!keys.verify_request("PUT", "/g/a/b", 5, &t[..31], b"body"));
        assert_ne!(keys.response_mac(1, b"x"), keys.response_mac(2, b"x"));
        assert_ne!(keys.response_mac(1, b"x"), keys.response_mac(1, b"y"));
    }
}
