//! Keys, the device certificate, and the exact bytes each signature covers.
//!
//! See `docs/PROTOCOL.md` §3. Three keys per device:
//!
//! | Key | Algorithm | Where | Used for |
//! |---|---|---|---|
//! | device key | ECDSA P-256 | secure hardware, non-exportable, unlock-gated | registration, signing the [`DeviceCert`] |
//! | transport key | Ed25519 | software, encrypted at rest | iroh endpoint identity (QUIC/TLS), server login, held-file header signatures |
//! | hold key | X25519 | software, encrypted at rest | receiving held files (HPKE recipient key) |
//!
//! The device key certifies the other two in a [`DeviceCert`]. Contacts pin the device
//! key; a transport or hold key is trusted only through a valid certificate from it.
//!
//! Every signed message uses a fixed byte layout defined here (never a serde encoding),
//! starting with a NUL-terminated domain tag so a signature for one purpose can never be
//! valid for another.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::bytes::{ByteBuf, fixed_bytes};
use crate::ids::Nonce;
use crate::username::Username;

fixed_bytes!(
    /// Device public key: P-256, uncompressed SEC1 (`0x04 || X || Y`, 65 bytes). This is
    /// the format Secure Enclave exports and the one `ring` verifies.
    DeviceKey, 65, debug = short
);

fixed_bytes!(
    /// Transport public key: Ed25519 (32 bytes). Equal to the device's iroh endpoint id.
    TransportKey, 32, debug = short
);

fixed_bytes!(
    /// Hold public key: X25519 (32 bytes). Held files are encrypted to it with HPKE.
    HoldKey, 32, debug = short
);

fixed_bytes!(
    /// Ed25519 signature by a transport key (64 bytes).
    Ed25519Signature, 64, debug = short
);

/// Maximum length of a DER-encoded P-256 ECDSA signature.
pub const ECDSA_P256_DER_MAX: usize = 72;

/// ECDSA P-256 / SHA-256 signature by a device key, ASN.1 DER (X9.62) as produced by
/// Android Keystore (`SHA256withECDSA`) and Secure Enclave
/// (`ecdsaSignatureMessageX962SHA256`). Length 8..=72.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct EcdsaSignature(ByteBuf);

impl EcdsaSignature {
    /// Wraps DER bytes, checking only the length bounds (verification checks the rest).
    pub fn from_der(der: Vec<u8>) -> Result<Self, crate::bytes::BytesError> {
        if (8..=ECDSA_P256_DER_MAX).contains(&der.len()) {
            Ok(Self(ByteBuf(der)))
        } else {
            Err(crate::bytes::BytesError::Length {
                expected: ECDSA_P256_DER_MAX,
                actual: der.len(),
            })
        }
    }

    /// The DER bytes.
    pub fn as_der(&self) -> &[u8] {
        &self.0.0
    }
}

impl std::fmt::Debug for EcdsaSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EcdsaSignature({} bytes)", self.0.len())
    }
}

impl Serialize for EcdsaSignature {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de> Deserialize<'de> for EcdsaSignature {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let b = ByteBuf::deserialize(d)?;
        Self::from_der(b.0).map_err(serde::de::Error::custom)
    }
}

/// Current [`DeviceCert`] layout version.
pub const DEVICE_CERT_VERSION: u16 = 1;

/// The device key's statement "these are my current transport and hold keys".
///
/// Stored by the server at registration and rotation, served to contacts with the
/// contact list, and sent by each peer in `Hello`. A verifier checks, in order:
/// 1. `version` is supported;
/// 2. `signature` verifies over [`DeviceCert::signing_bytes`] with `device_key`;
/// 3. `device_key` equals the key pinned for this contact;
/// 4. on a peer connection, `transport_key` equals the authenticated iroh endpoint id;
/// 5. `generation` is not lower than the highest generation already seen for this
///    device key (rollback protection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCert {
    /// Layout version of [`DeviceCert::signing_bytes`].
    pub version: u16,
    /// The certifying hardware key.
    pub device_key: DeviceKey,
    /// Certified Ed25519 transport key (iroh endpoint id).
    pub transport_key: TransportKey,
    /// Certified X25519 hold key.
    pub hold_key: HoldKey,
    /// Starts at 1; incremented by every rotation under the same device key.
    pub generation: u32,
    /// Unix seconds when the device signed this certificate.
    pub issued_at: i64,
    /// Device-key signature over [`DeviceCert::signing_bytes`].
    pub signature: EcdsaSignature,
}

/// Domain tag for [`DeviceCert::signing_bytes`].
pub const DEVICE_CERT_DOMAIN: &[u8] = b"synk/device-cert/v1\0";
/// Domain tag for [`registration_proof_bytes`].
pub const REGISTER_DOMAIN: &[u8] = b"synk/register/v1\0";
/// Domain tag for [`rotation_proof_bytes`].
pub const ROTATE_DOMAIN: &[u8] = b"synk/rotate/v1\0";
/// Domain tag for [`login_proof_bytes`].
pub const LOGIN_DOMAIN: &[u8] = b"synk/login/v1\0";

impl DeviceCert {
    /// The exact bytes the device key signs:
    /// `DEVICE_CERT_DOMAIN || version u16 BE || device_key (65) || transport_key (32)
    ///  || hold_key (32) || generation u32 BE || issued_at i64 BE`.
    pub fn signing_bytes(&self) -> Vec<u8> {
        cert_signing_bytes(
            self.version,
            &self.device_key,
            &self.transport_key,
            &self.hold_key,
            self.generation,
            self.issued_at,
        )
    }
}

/// [`DeviceCert::signing_bytes`] for a certificate that is not signed yet.
pub fn cert_signing_bytes(
    version: u16,
    device_key: &DeviceKey,
    transport_key: &TransportKey,
    hold_key: &HoldKey,
    generation: u32,
    issued_at: i64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(DEVICE_CERT_DOMAIN.len() + 2 + 65 + 32 + 32 + 4 + 8);
    out.extend_from_slice(DEVICE_CERT_DOMAIN);
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(device_key.as_bytes());
    out.extend_from_slice(transport_key.as_bytes());
    out.extend_from_slice(hold_key.as_bytes());
    out.extend_from_slice(&generation.to_be_bytes());
    out.extend_from_slice(&issued_at.to_be_bytes());
    out
}

/// Bytes the device key signs to register a username (SPEC §5 "proven by signing a
/// server nonce"): `REGISTER_DOMAIN || nonce (32) || len u8 || username || cert bytes`,
/// where `cert bytes` is [`DeviceCert::signing_bytes`] of the certificate submitted in
/// the same request.
pub fn registration_proof_bytes(nonce: &Nonce, username: &Username, cert: &DeviceCert) -> Vec<u8> {
    let name = username.as_str().as_bytes();
    let cert_bytes = cert.signing_bytes();
    let mut out =
        Vec::with_capacity(REGISTER_DOMAIN.len() + 32 + 1 + name.len() + cert_bytes.len());
    out.extend_from_slice(REGISTER_DOMAIN);
    out.extend_from_slice(nonce.as_bytes());
    // Usernames are at most 24 bytes, so the length always fits in a u8.
    out.push(u8::try_from(name.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(name);
    out.extend_from_slice(&cert_bytes);
    out
}

/// Bytes the device key signs to replace its certificate (new transport or hold key):
/// `ROTATE_DOMAIN || nonce (32) || new cert bytes`.
pub fn rotation_proof_bytes(nonce: &Nonce, new_cert: &DeviceCert) -> Vec<u8> {
    let cert_bytes = new_cert.signing_bytes();
    let mut out = Vec::with_capacity(ROTATE_DOMAIN.len() + 32 + cert_bytes.len());
    out.extend_from_slice(ROTATE_DOMAIN);
    out.extend_from_slice(nonce.as_bytes());
    out.extend_from_slice(&cert_bytes);
    out
}

/// Bytes the transport key signs to log in: `LOGIN_DOMAIN || nonce (32) || transport_key`.
pub fn login_proof_bytes(nonce: &Nonce, transport_key: &TransportKey) -> Vec<u8> {
    let mut out = Vec::with_capacity(LOGIN_DOMAIN.len() + 64);
    out.extend_from_slice(LOGIN_DOMAIN);
    out.extend_from_slice(nonce.as_bytes());
    out.extend_from_slice(transport_key.as_bytes());
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample_cert() -> DeviceCert {
        let mut device = [0x11u8; 65];
        device[0] = 0x04;
        DeviceCert {
            version: DEVICE_CERT_VERSION,
            device_key: DeviceKey(device),
            transport_key: TransportKey([0x22; 32]),
            hold_key: HoldKey([0x33; 32]),
            generation: 1,
            issued_at: 1_763_000_000,
            signature: EcdsaSignature::from_der(vec![0x30; 70]).expect("valid length"),
        }
    }

    #[test]
    fn cert_signing_bytes_layout_is_fixed() {
        let cert = sample_cert();
        let bytes = cert.signing_bytes();
        assert_eq!(
            bytes.len(),
            DEVICE_CERT_DOMAIN.len() + 2 + 65 + 32 + 32 + 4 + 8
        );
        assert!(bytes.starts_with(DEVICE_CERT_DOMAIN));
        // Any field change changes the signed bytes.
        let mut other = cert.clone();
        other.generation = 2;
        assert_ne!(other.signing_bytes(), bytes);
        // The signature itself is not covered.
        other = cert.clone();
        other.signature = EcdsaSignature::from_der(vec![0x30; 71]).expect("valid length");
        assert_eq!(other.signing_bytes(), bytes);
    }

    #[test]
    fn proofs_are_domain_separated() {
        let cert = sample_cert();
        let nonce = Nonce([5; 32]);
        let user = Username::parse("sam").expect("valid");
        let reg = registration_proof_bytes(&nonce, &user, &cert);
        let rot = rotation_proof_bytes(&nonce, &cert);
        let login = login_proof_bytes(&nonce, &cert.transport_key);
        assert!(reg.starts_with(REGISTER_DOMAIN));
        assert!(rot.starts_with(ROTATE_DOMAIN));
        assert!(login.starts_with(LOGIN_DOMAIN));
        assert_ne!(reg, rot);
    }

    #[test]
    fn ecdsa_signature_length_bounds() {
        assert!(EcdsaSignature::from_der(vec![0; 7]).is_err());
        assert!(EcdsaSignature::from_der(vec![0; 73]).is_err());
        assert!(EcdsaSignature::from_der(vec![0; 72]).is_ok());
    }

    #[test]
    fn cert_round_trips_in_cbor_and_json() {
        let cert = sample_cert();
        let mut cbor = Vec::new();
        ciborium::into_writer(&cert, &mut cbor).expect("encode");
        let back: DeviceCert = ciborium::from_reader(cbor.as_slice()).expect("decode");
        assert_eq!(back, cert);
        let json = serde_json::to_string(&cert).expect("encode");
        let back: DeviceCert = serde_json::from_str(&json).expect("decode");
        assert_eq!(back, cert);
    }
}
