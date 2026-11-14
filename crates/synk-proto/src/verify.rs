//! Signature verification for the identity layouts in [`crate::identity`].
//!
//! Behind the `verify` feature so that crates which only move bytes do not link a crypto
//! library. Uses `ring` only: ECDSA P-256 / SHA-256 with ASN.1 DER signatures over
//! uncompressed SEC1 keys (`ECDSA_P256_SHA256_ASN1`), and Ed25519 (`ED25519`).
//!
//! Every function checks a complete statement (domain tag included, via the byte-layout
//! helpers in [`crate::identity`]), so callers cannot verify the wrong bytes by mistake.

use ring::signature::{ECDSA_P256_SHA256_ASN1, ED25519, UnparsedPublicKey};

use crate::identity::{
    DEVICE_CERT_VERSION, DeviceCert, DeviceKey, EcdsaSignature, Ed25519Signature, TransportKey,
    login_proof_bytes, registration_proof_bytes, rotation_proof_bytes,
};
use crate::ids::Nonce;
use crate::username::Username;

/// Why a verification failed. Carries no key or signature bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// The certificate layout version is not supported.
    #[error("unsupported certificate version")]
    CertVersion,
    /// The certificate's own signature does not verify under its device key.
    #[error("certificate signature does not verify")]
    CertSignature,
    /// A proof or login signature does not verify.
    #[error("signature does not verify")]
    Signature,
}

/// Verifies a device-key (P-256, DER) signature over `message`.
pub fn verify_device_signature(
    device_key: &DeviceKey,
    message: &[u8],
    signature: &EcdsaSignature,
) -> Result<(), VerifyError> {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, device_key.as_bytes())
        .verify(message, signature.as_der())
        .map_err(|_| VerifyError::Signature)
}

/// Verifies a transport-key (Ed25519) signature over `message`.
pub fn verify_transport_signature(
    transport_key: &TransportKey,
    message: &[u8],
    signature: &Ed25519Signature,
) -> Result<(), VerifyError> {
    UnparsedPublicKey::new(&ED25519, transport_key.as_bytes())
        .verify(message, signature.as_bytes())
        .map_err(|_| VerifyError::Signature)
}

impl DeviceCert {
    /// Checks steps 1–2 of the verifier list on [`DeviceCert`]: the layout version is
    /// supported and the signature verifies under the certificate's own device key.
    /// Pinning, endpoint binding, and generation checks are the caller's.
    pub fn verify_self_signature(&self) -> Result<(), VerifyError> {
        if self.version != DEVICE_CERT_VERSION {
            return Err(VerifyError::CertVersion);
        }
        verify_device_signature(&self.device_key, &self.signing_bytes(), &self.signature)
            .map_err(|_| VerifyError::CertSignature)
    }
}

/// Verifies a registration: the certificate is self-signed by its device key, and
/// `proof` is that device key's signature over
/// [`registration_proof_bytes`]`(nonce, username, cert)`.
pub fn verify_registration(
    nonce: &Nonce,
    username: &Username,
    cert: &DeviceCert,
    proof: &EcdsaSignature,
) -> Result<(), VerifyError> {
    cert.verify_self_signature()?;
    verify_device_signature(
        &cert.device_key,
        &registration_proof_bytes(nonce, username, cert),
        proof,
    )
}

/// Verifies a rotation: the new certificate is self-signed by its device key, and
/// `proof` is that device key's signature over [`rotation_proof_bytes`]`(nonce, cert)`.
/// The caller still checks that `new_cert.device_key` is the stored one and the
/// generation rule.
pub fn verify_rotation(
    nonce: &Nonce,
    new_cert: &DeviceCert,
    proof: &EcdsaSignature,
) -> Result<(), VerifyError> {
    new_cert.verify_self_signature()?;
    verify_device_signature(
        &new_cert.device_key,
        &rotation_proof_bytes(nonce, new_cert),
        proof,
    )
}

/// Verifies a login: `signature` is the transport key's signature over
/// [`login_proof_bytes`]`(nonce, transport_key)`.
pub fn verify_login(
    nonce: &Nonce,
    transport_key: &TransportKey,
    signature: &Ed25519Signature,
) -> Result<(), VerifyError> {
    verify_transport_signature(
        transport_key,
        &login_proof_bytes(nonce, transport_key),
        signature,
    )
}

/// Why a held-file delivery receipt was not accepted (security review M1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReceiptError {
    /// No receipt, or bytes that do not decode as a [`crate::hold::HoldReceipt`].
    #[error("no readable receipt")]
    Missing,
    /// The receipt layout version is not supported.
    #[error("unsupported receipt version")]
    Version,
    /// The certificate is not the receiver's: another device key, or not self-signed.
    #[error("receipt certificate is not the receiver's")]
    Cert,
    /// The certificate is older than the newest one known for the receiver.
    #[error("receipt certificate is outdated")]
    Rollback,
    /// The signature does not verify for this hold, transfer, file, and root.
    #[error("receipt signature does not verify")]
    Signature,
}

/// Checks a delivery receipt from the hold store before a held file counts as
/// delivered: it decodes; its certificate verifies under `receiver` (the pinned device
/// key) at a generation not below `min_generation` (the newest the sender knows); and
/// its signature verifies under that certificate's transport key over
/// [`crate::hold::receipt_signing_bytes`] for exactly this hold, transfer, file, and
/// root.
pub fn verify_hold_receipt(
    receipt: Option<&[u8]>,
    receiver: &DeviceKey,
    min_generation: u32,
    hold_id: &crate::ids::HoldId,
    transfer_id: &crate::ids::TransferId,
    file_index: u32,
    root: &crate::bytes::Hash,
) -> Result<(), ReceiptError> {
    use crate::hold::{HOLD_RECEIPT_VERSION, HoldReceipt, MAX_RECEIPT_LEN, receipt_signing_bytes};
    let bytes = receipt
        .filter(|b| !b.is_empty() && b.len() <= MAX_RECEIPT_LEN)
        .ok_or(ReceiptError::Missing)?;
    let receipt: HoldReceipt = crate::codec::from_cbor(bytes).map_err(|_| ReceiptError::Missing)?;
    if receipt.version != HOLD_RECEIPT_VERSION {
        return Err(ReceiptError::Version);
    }
    if receipt.cert.device_key != *receiver || receipt.cert.verify_self_signature().is_err() {
        return Err(ReceiptError::Cert);
    }
    if receipt.cert.generation < min_generation {
        return Err(ReceiptError::Rollback);
    }
    verify_transport_signature(
        &receipt.cert.transport_key,
        &receipt_signing_bytes(hold_id, transfer_id, file_index, root),
        &receipt.signature,
    )
    .map_err(|_| ReceiptError::Signature)
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _,
    };

    use super::*;
    use crate::identity::{HoldKey, cert_signing_bytes};

    struct Keys {
        rng: SystemRandom,
        device: EcdsaKeyPair,
        transport: Ed25519KeyPair,
    }

    fn keys() -> Keys {
        let rng = SystemRandom::new();
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("gen");
        let device =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .expect("parse");
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("gen");
        let transport = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse");
        Keys {
            rng,
            device,
            transport,
        }
    }

    impl Keys {
        fn device_key(&self) -> DeviceKey {
            DeviceKey::from_slice(self.device.public_key().as_ref()).expect("65 bytes")
        }
        fn transport_key(&self) -> TransportKey {
            TransportKey::from_slice(self.transport.public_key().as_ref()).expect("32 bytes")
        }
        fn device_sign(&self, msg: &[u8]) -> EcdsaSignature {
            let sig = self.device.sign(&self.rng, msg).expect("sign");
            EcdsaSignature::from_der(sig.as_ref().to_vec()).expect("der length")
        }
        fn cert(&self, generation: u32) -> DeviceCert {
            let (dk, tk, hk) = (self.device_key(), self.transport_key(), HoldKey([7; 32]));
            let bytes = cert_signing_bytes(DEVICE_CERT_VERSION, &dk, &tk, &hk, generation, 1_000);
            DeviceCert {
                version: DEVICE_CERT_VERSION,
                device_key: dk,
                transport_key: tk,
                hold_key: hk,
                generation,
                issued_at: 1_000,
                signature: self.device_sign(&bytes),
            }
        }
    }

    #[test]
    fn hold_receipt_verifies_only_for_its_hold_file_and_receiver() {
        use crate::bytes::Hash;
        use crate::hold::{
            HOLD_RECEIPT_VERSION, HoldReceipt, MAX_RECEIPT_LEN, receipt_signing_bytes,
        };
        use crate::ids::{HoldId, TransferId};

        let k = keys();
        let (h, t, root) = (HoldId([1; 16]), TransferId([2; 16]), Hash([3; 32]));
        let make = |cert: DeviceCert, msg: &[u8]| {
            let sig = Ed25519Signature::from_slice(k.transport.sign(msg).as_ref()).expect("64");
            crate::codec::to_cbor(&HoldReceipt {
                version: HOLD_RECEIPT_VERSION,
                cert,
                signature: sig,
            })
            .expect("encodes")
        };
        let good = make(k.cert(2), &receipt_signing_bytes(&h, &t, 4, &root));
        let dk = k.device_key();
        let check =
            |bytes: Option<&[u8]>, min: u32, h: &HoldId, t: &TransferId, f: u32, r: &Hash| {
                verify_hold_receipt(bytes, &dk, min, h, t, f, r)
            };
        assert_eq!(check(Some(&good), 2, &h, &t, 4, &root), Ok(()));
        assert_eq!(check(Some(&good), 1, &h, &t, 4, &root), Ok(()));
        // The server's word alone, or garbage, is no receipt.
        assert_eq!(check(None, 1, &h, &t, 4, &root), Err(ReceiptError::Missing));
        assert_eq!(
            check(Some(&[]), 1, &h, &t, 4, &root),
            Err(ReceiptError::Missing)
        );
        assert_eq!(
            check(Some(&[1, 2, 3]), 1, &h, &t, 4, &root),
            Err(ReceiptError::Missing)
        );
        let huge = vec![0u8; MAX_RECEIPT_LEN + 1];
        assert_eq!(
            check(Some(&huge), 1, &h, &t, 4, &root),
            Err(ReceiptError::Missing)
        );
        // Moved to another hold, send, file, or root.
        let sig = Err(ReceiptError::Signature);
        assert_eq!(check(Some(&good), 1, &HoldId([9; 16]), &t, 4, &root), sig);
        assert_eq!(
            check(Some(&good), 1, &h, &TransferId([9; 16]), 4, &root),
            sig
        );
        assert_eq!(check(Some(&good), 1, &h, &t, 5, &root), sig);
        assert_eq!(check(Some(&good), 1, &h, &t, 4, &Hash([9; 32])), sig);
        // Signed over the header-signature domain instead: refused.
        let mut wrong_domain = crate::hold::HOLD_SIGNATURE_DOMAIN.to_vec();
        wrong_domain.extend_from_slice(
            &receipt_signing_bytes(&h, &t, 4, &root)[crate::hold::HOLD_RECEIPT_DOMAIN.len()..],
        );
        assert_eq!(
            check(Some(&make(k.cert(2), &wrong_domain)), 1, &h, &t, 4, &root),
            sig
        );
        // An older certificate than the newest known.
        assert_eq!(
            check(Some(&good), 3, &h, &t, 4, &root),
            Err(ReceiptError::Rollback)
        );
        // Another device's certificate (the server cannot sign as the receiver).
        let other = keys();
        let foreign = {
            let msg = receipt_signing_bytes(&h, &t, 4, &root);
            let sig =
                Ed25519Signature::from_slice(other.transport.sign(&msg).as_ref()).expect("64");
            crate::codec::to_cbor(&HoldReceipt {
                version: HOLD_RECEIPT_VERSION,
                cert: other.cert(2),
                signature: sig,
            })
            .expect("encodes")
        };
        assert_eq!(
            check(Some(&foreign), 1, &h, &t, 4, &root),
            Err(ReceiptError::Cert)
        );
        // A certificate whose fields were changed after signing.
        let mut forged = k.cert(2);
        forged.generation = 9;
        let bad = make(forged, &receipt_signing_bytes(&h, &t, 4, &root));
        assert_eq!(
            check(Some(&bad), 1, &h, &t, 4, &root),
            Err(ReceiptError::Cert)
        );
        // Unknown layout version.
        let mut v2: HoldReceipt = crate::codec::from_cbor(&good).expect("decodes");
        v2.version = 2;
        let v2 = crate::codec::to_cbor(&v2).expect("encodes");
        assert_eq!(
            check(Some(&v2), 1, &h, &t, 4, &root),
            Err(ReceiptError::Version)
        );
    }

    #[test]
    fn valid_registration_verifies_and_tampering_fails() {
        let k = keys();
        let nonce = Nonce([1; 32]);
        let user = Username::parse("sam").expect("valid");
        let cert = k.cert(1);
        let proof = k.device_sign(&registration_proof_bytes(&nonce, &user, &cert));
        assert_eq!(verify_registration(&nonce, &user, &cert, &proof), Ok(()));

        // Other nonce or username: proof fails.
        assert_eq!(
            verify_registration(&Nonce([2; 32]), &user, &cert, &proof),
            Err(VerifyError::Signature)
        );
        let other = Username::parse("sammy").expect("valid");
        assert_eq!(
            verify_registration(&nonce, &other, &cert, &proof),
            Err(VerifyError::Signature)
        );

        // A field changed after signing: the cert fails.
        let mut bad = cert.clone();
        bad.transport_key = TransportKey([9; 32]);
        assert_eq!(
            verify_registration(&nonce, &user, &bad, &proof),
            Err(VerifyError::CertSignature)
        );
        let mut bad = cert.clone();
        bad.version = 2;
        assert_eq!(bad.verify_self_signature(), Err(VerifyError::CertVersion));
    }

    #[test]
    fn proofs_do_not_cross_domains() {
        let k = keys();
        let nonce = Nonce([3; 32]);
        let cert = k.cert(2);
        let rot = k.device_sign(&rotation_proof_bytes(&nonce, &cert));
        assert_eq!(verify_rotation(&nonce, &cert, &rot), Ok(()));
        let user = Username::parse("sam").expect("valid");
        assert_eq!(
            verify_registration(&nonce, &user, &cert, &rot),
            Err(VerifyError::Signature)
        );
    }

    #[test]
    fn login_signature() {
        let k = keys();
        let nonce = Nonce([4; 32]);
        let tk = k.transport_key();
        let sig = k.transport.sign(&login_proof_bytes(&nonce, &tk));
        let sig = Ed25519Signature::from_slice(sig.as_ref()).expect("64 bytes");
        assert_eq!(verify_login(&nonce, &tk, &sig), Ok(()));
        assert_eq!(
            verify_login(&Nonce([5; 32]), &tk, &sig),
            Err(VerifyError::Signature)
        );
        assert_eq!(
            verify_login(&nonce, &TransportKey([1; 32]), &sig),
            Err(VerifyError::Signature)
        );
    }

    #[test]
    fn garbage_keys_are_rejected_not_panicking() {
        let sig = EcdsaSignature::from_der(vec![0x30; 70]).expect("len");
        assert!(verify_device_signature(&DeviceKey([0; 65]), b"x", &sig).is_err());
    }
}
