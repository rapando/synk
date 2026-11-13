//! This device's keys and certificate, and checking a peer's certificate
//! (`docs/PROTOCOL.md` §3, §4.2).
//!
//! The hardware device key (P-256, unlock-gated) sits behind [`DeviceSigner`]; the engine
//! only needs it to sign a [`DeviceCert`] for the software transport and hold keys, and
//! the registration and rotation proofs (`crate::link`). [`SoftwareDeviceSigner`] is the
//! stand-in for tests and `synk-cli` until the platform signers exist (task 14). It is a
//! real P-256 key, so certificate verification is never skipped.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair};
use synk_proto::identity::{
    DEVICE_CERT_VERSION, DeviceCert, DeviceKey, EcdsaSignature, Ed25519Signature, HoldKey,
    TransportKey, cert_signing_bytes,
};

/// Errors creating or checking keys and certificates. Never carries key bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    /// The system random generator failed.
    #[error("random generator failed")]
    Random,
    /// Stored key bytes are not a valid key.
    #[error("invalid key material")]
    InvalidKey,
    /// The device signer refused or failed.
    #[error("device signer failed: {0}")]
    Signer(String),
    /// The certificate does not certify this device's transport key.
    #[error("certificate does not match the transport key")]
    CertMismatch,
}

/// Fills `out` from the operating system's secure random generator.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], IdentityError> {
    let mut out = [0u8; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| IdentityError::Random)?;
    Ok(out)
}

/// What a device-key signature is for. A platform signer may show it in its unlock
/// prompt; the engine asks only for these two (PROTOCOL §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignPurpose {
    /// Registering a username: the first certificate and the proof over the server's
    /// challenge (two messages, one unlock).
    Register,
    /// Replacing the certificate with new transport and hold keys: the certificate and
    /// the rotation proof (two messages, one unlock).
    RotateKeys,
}

/// Why the device key did not sign. Never carries key or message bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignError {
    /// The person dismissed or failed the unlock prompt. Nothing was signed; the flow
    /// that asked can simply be started again.
    #[error("the unlock was cancelled")]
    Cancelled,
    /// The key is gone for good (for example the device passcode was removed). The
    /// identity cannot be used any more; the user registers again (device-identity
    /// skill: no recovery).
    #[error("the device key is permanently invalidated")]
    KeyInvalidated,
    /// The key exists but cannot be used right now (locked, hardware busy). Retry later.
    #[error("the device key is not available: {0}")]
    Unavailable(String),
    /// Any other failure.
    #[error("device key signing failed: {0}")]
    Failed(String),
}

/// The result of [`DeviceSigner::sign`]: one DER signature per message, in order.
pub type SignFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<EcdsaSignature>, SignError>> + Send + 'a>>;

/// Signs with the device key.
///
/// Hardware implementations (Secure Enclave, Android Keystore; task 14) usually show an
/// unlock prompt, which the person may cancel and which takes as long as they need, so
/// signing is asynchronous and every message of one operation is passed at once: the
/// implementation should unlock once and sign them all (Android: one `CryptoObject`
/// prompt per signature, or a short auth-validity window; macOS: `LAContext` reuse).
/// The engine asks only when a username is registered or the keys are rotated; logins
/// use the transport key and never prompt.
///
/// Contract: either every message is signed (`Ok` with exactly `messages.len()`
/// signatures, ECDSA P-256 / SHA-256, ASN.1 DER) or none is used (`Err`). Callers
/// write nothing durable before the signatures arrive, so a cancel leaves no partial
/// state behind.
pub trait DeviceSigner: Send + Sync {
    /// The device public key (uncompressed SEC1, 65 bytes).
    fn device_key(&self) -> DeviceKey;
    /// Signs every message of `messages` after at most one unlock.
    fn sign(&self, purpose: SignPurpose, messages: Vec<Vec<u8>>) -> SignFuture<'_>;
}

impl fmt::Debug for dyn DeviceSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceSigner({:?})", self.device_key())
    }
}

/// A P-256 device key held in memory (tests, `synk-cli`). Not hardware-backed.
pub struct SoftwareDeviceSigner {
    pair: EcdsaKeyPair,
    pkcs8: Vec<u8>,
    rng: SystemRandom,
}

impl fmt::Debug for SoftwareDeviceSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SoftwareDeviceSigner({:?})", self.device_key())
    }
}

impl SoftwareDeviceSigner {
    /// A new random key.
    pub fn generate() -> Result<Self, IdentityError> {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| IdentityError::Random)?;
        Self::from_pkcs8(doc.as_ref())
    }

    /// Loads a key saved with [`SoftwareDeviceSigner::pkcs8`].
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, IdentityError> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &rng)
            .map_err(|_| IdentityError::InvalidKey)?;
        Ok(Self {
            pair,
            pkcs8: pkcs8.to_vec(),
            rng,
        })
    }

    /// The private key as PKCS#8 DER, for a key file. Secret.
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// Signs one message at once (no prompt: the key is in memory).
    pub fn sign_now(&self, message: &[u8]) -> Result<EcdsaSignature, IdentityError> {
        let sig = self
            .pair
            .sign(&self.rng, message)
            .map_err(|_| IdentityError::Signer("signing failed".into()))?;
        EcdsaSignature::from_der(sig.as_ref().to_vec())
            .map_err(|_| IdentityError::Signer("bad signature length".into()))
    }
}

impl DeviceSigner for SoftwareDeviceSigner {
    fn device_key(&self) -> DeviceKey {
        // ring encodes P-256 public keys as uncompressed SEC1, 65 bytes.
        let mut key = [0u8; DeviceKey::LEN];
        let public = self.pair.public_key().as_ref();
        if public.len() == key.len() {
            key.copy_from_slice(public);
        }
        DeviceKey(key)
    }

    fn sign(&self, _purpose: SignPurpose, messages: Vec<Vec<u8>>) -> SignFuture<'_> {
        let result = messages
            .iter()
            .map(|m| {
                self.sign_now(m)
                    .map_err(|e| SignError::Failed(e.to_string()))
            })
            .collect();
        Box::pin(std::future::ready(result))
    }
}

/// Ed25519 transport secret key (the iroh endpoint identity), as its 32-byte seed.
#[derive(Clone)]
pub struct TransportSecret([u8; 32]);

impl fmt::Debug for TransportSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TransportSecret(<redacted>)")
    }
}

impl TransportSecret {
    /// A new random key.
    pub fn generate() -> Result<Self, IdentityError> {
        Ok(Self(random_bytes()?))
    }

    /// From a stored seed.
    pub fn from_bytes(seed: [u8; 32]) -> Self {
        Self(seed)
    }

    /// The seed, for storage. Secret.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// The public key (RFC 8032 derivation from the seed).
    pub fn public(&self) -> Result<TransportKey, IdentityError> {
        let pair =
            Ed25519KeyPair::from_seed_unchecked(&self.0).map_err(|_| IdentityError::InvalidKey)?;
        TransportKey::from_slice(pair.public_key().as_ref()).map_err(|_| IdentityError::InvalidKey)
    }

    /// Ed25519 signature over `message` (server login, PROTOCOL §3.3).
    pub fn sign(&self, message: &[u8]) -> Result<Ed25519Signature, IdentityError> {
        let pair =
            Ed25519KeyPair::from_seed_unchecked(&self.0).map_err(|_| IdentityError::InvalidKey)?;
        Ed25519Signature::from_slice(pair.sign(message).as_ref())
            .map_err(|_| IdentityError::InvalidKey)
    }
}

/// X25519 hold secret key. Unused until the held route (task 10) decrypts with it; kept
/// here so the certificate carries a real key and key files keep the secret.
#[derive(Clone)]
pub struct HoldSecret([u8; 32]);

impl fmt::Debug for HoldSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HoldSecret(<redacted>)")
    }
}

impl HoldSecret {
    /// A new random key.
    pub fn generate() -> Result<Self, IdentityError> {
        Ok(Self(random_bytes()?))
    }

    /// From stored bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The secret, for storage. Secret.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// The X25519 public key.
    pub fn public(&self) -> HoldKey {
        HoldKey(curve25519_dalek::MontgomeryPoint::mul_base_clamped(self.0).to_bytes())
    }
}

/// This device's network identity: the transport secret and the certificate the device
/// key issued for it.
#[derive(Debug, Clone)]
pub struct LocalIdentity {
    transport: TransportSecret,
    cert: DeviceCert,
}

/// A certificate for `transport` and `hold` under `device_key`, not yet signed: its
/// `signature` is a placeholder until [`with_signature`] fills it in. Its
/// [`DeviceCert::signing_bytes`] are what the device key signs.
pub fn unsigned_cert(
    device_key: DeviceKey,
    transport: &TransportSecret,
    hold: &HoldSecret,
    generation: u32,
    issued_at: i64,
) -> Result<DeviceCert, IdentityError> {
    Ok(DeviceCert {
        version: DEVICE_CERT_VERSION,
        device_key,
        transport_key: transport.public()?,
        hold_key: hold.public(),
        generation,
        issued_at,
        // Placeholder of the smallest accepted length; never sent.
        signature: EcdsaSignature::from_der(vec![0; 8]).map_err(|_| IdentityError::InvalidKey)?,
    })
}

/// `cert` with its device-key signature, checked: a signer that returned a signature
/// that does not verify under the certificate's device key is refused.
pub fn with_signature(
    mut cert: DeviceCert,
    signature: EcdsaSignature,
) -> Result<DeviceCert, IdentityError> {
    cert.signature = signature;
    cert.verify_self_signature().map_err(|_| {
        IdentityError::Signer("the device key returned an invalid signature".into())
    })?;
    Ok(cert)
}

impl LocalIdentity {
    /// Signs a new certificate for `transport` and `hold` with a software device key
    /// (tests and `synk-cli` cards; the server flows sign through [`DeviceSigner`]).
    pub fn certify(
        signer: &SoftwareDeviceSigner,
        transport: TransportSecret,
        hold: &HoldSecret,
        generation: u32,
        issued_at: i64,
    ) -> Result<Self, IdentityError> {
        let device_key = signer.device_key();
        let transport_key = transport.public()?;
        let hold_key = hold.public();
        let bytes = cert_signing_bytes(
            DEVICE_CERT_VERSION,
            &device_key,
            &transport_key,
            &hold_key,
            generation,
            issued_at,
        );
        let signature = signer.sign_now(&bytes)?;
        Ok(Self {
            transport,
            cert: DeviceCert {
                version: DEVICE_CERT_VERSION,
                device_key,
                transport_key,
                hold_key,
                generation,
                issued_at,
                signature,
            },
        })
    }

    /// Restores an identity from a stored secret and certificate; checks that the
    /// certificate is valid and certifies this transport key.
    pub fn from_parts(transport: TransportSecret, cert: DeviceCert) -> Result<Self, IdentityError> {
        cert.verify_self_signature()
            .map_err(|_| IdentityError::CertMismatch)?;
        if cert.transport_key != transport.public()? {
            return Err(IdentityError::CertMismatch);
        }
        Ok(Self { transport, cert })
    }

    /// Test only: an identity whose certificate is for a different transport key.
    #[cfg(test)]
    pub(crate) fn mismatched_for_test(transport: TransportSecret, cert: DeviceCert) -> Self {
        Self { transport, cert }
    }

    /// The transport secret (given to the network layer).
    pub fn transport_secret(&self) -> &TransportSecret {
        &self.transport
    }

    /// The certificate sent in `Hello`.
    pub fn cert(&self) -> &DeviceCert {
        &self.cert
    }

    /// The device key.
    pub fn device_key(&self) -> DeviceKey {
        self.cert.device_key
    }
}

/// Why a peer's certificate was refused (all map to `ErrorCode::BadCertificate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CertCheckError {
    /// Unsupported version or the signature does not verify.
    #[error("certificate does not verify")]
    Invalid,
    /// Signed by a device key other than the one pinned for this contact.
    #[error("certificate is from a device key other than the pinned one")]
    NotPinned,
    /// Certifies a transport key other than the connection's authenticated endpoint id.
    #[error("certificate is for another transport key")]
    TransportMismatch,
    /// Older generation than one already seen (rollback).
    #[error("certificate generation went backwards")]
    Rollback,
}

/// The checks of `docs/PROTOCOL.md` §4.2 step 2–3 for a peer's `Hello` certificate.
pub fn check_peer_cert(
    cert: &DeviceCert,
    pinned: &DeviceKey,
    remote_transport: &TransportKey,
    highest_generation: Option<u32>,
) -> Result<(), CertCheckError> {
    cert.verify_self_signature()
        .map_err(|_| CertCheckError::Invalid)?;
    if cert.device_key != *pinned {
        return Err(CertCheckError::NotPinned);
    }
    if cert.transport_key != *remote_transport {
        return Err(CertCheckError::TransportMismatch);
    }
    if highest_generation.is_some_and(|g| cert.generation < g) {
        return Err(CertCheckError::Rollback);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(generation: u32) -> (SoftwareDeviceSigner, LocalIdentity) {
        let signer = SoftwareDeviceSigner::generate().expect("signer");
        let id = LocalIdentity::certify(
            &signer,
            TransportSecret::generate().expect("transport"),
            &HoldSecret::generate().expect("hold"),
            generation,
            1_000,
        )
        .expect("certify");
        (signer, id)
    }

    #[test]
    fn certified_identity_verifies_against_its_pinned_key() {
        let (signer, id) = identity(2);
        let cert = id.cert();
        let transport = id.transport_secret().public().expect("public");
        assert_eq!(
            check_peer_cert(cert, &signer.device_key(), &transport, Some(2)),
            Ok(())
        );
        assert_eq!(
            check_peer_cert(cert, &signer.device_key(), &transport, Some(3)),
            Err(CertCheckError::Rollback)
        );
        let (other, _) = identity(1);
        assert_eq!(
            check_peer_cert(cert, &other.device_key(), &transport, None),
            Err(CertCheckError::NotPinned)
        );
        assert_eq!(
            check_peer_cert(cert, &signer.device_key(), &TransportKey([1; 32]), None),
            Err(CertCheckError::TransportMismatch)
        );
        let mut tampered = cert.clone();
        tampered.generation += 1;
        assert_eq!(
            check_peer_cert(&tampered, &signer.device_key(), &transport, None),
            Err(CertCheckError::Invalid)
        );
    }

    #[test]
    fn from_parts_rejects_a_cert_for_another_key() {
        let (_, a) = identity(1);
        let (_, b) = identity(1);
        assert!(LocalIdentity::from_parts(a.transport_secret().clone(), a.cert().clone()).is_ok());
        assert_eq!(
            LocalIdentity::from_parts(a.transport_secret().clone(), b.cert().clone()).err(),
            Some(IdentityError::CertMismatch)
        );
    }

    #[test]
    fn signer_round_trips_through_pkcs8() {
        let s = SoftwareDeviceSigner::generate().expect("signer");
        let back = SoftwareDeviceSigner::from_pkcs8(s.pkcs8()).expect("load");
        assert_eq!(s.device_key(), back.device_key());
        assert_eq!(s.device_key().as_bytes()[0], 0x04);
    }

    #[test]
    fn unsigned_cert_is_signed_through_the_signer_and_checked() {
        let signer = SoftwareDeviceSigner::generate().expect("signer");
        let transport = TransportSecret::generate().expect("transport");
        let hold = HoldSecret::generate().expect("hold");
        let cert =
            unsigned_cert(signer.device_key(), &transport, &hold, 3, 77).expect("unsigned cert");
        let sigs = futures_ready(signer.sign(SignPurpose::RotateKeys, vec![cert.signing_bytes()]))
            .expect("signed");
        let signed = with_signature(cert.clone(), sigs[0].clone()).expect("valid");
        assert!(LocalIdentity::from_parts(transport.clone(), signed).is_ok());
        // A signature over something else is refused.
        let wrong = signer.sign_now(b"something else").expect("sig");
        assert!(with_signature(cert, wrong).is_err());
        // Login signatures verify under the transport key.
        let msg = b"login bytes";
        let sig = transport.sign(msg).expect("sign");
        let public = transport.public().expect("public");
        assert!(
            synk_proto::verify::verify_transport_signature(&public, msg, &sig).is_ok(),
            "transport signature verifies"
        );
    }

    /// Polls a future that is already complete (the software signer's).
    fn futures_ready(mut fut: SignFuture<'_>) -> Result<Vec<EcdsaSignature>, SignError> {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(r) => r,
            std::task::Poll::Pending => panic!("software signer never waits"),
        }
    }

    #[test]
    fn secrets_are_redacted() {
        let t = TransportSecret::from_bytes([7; 32]);
        assert_eq!(format!("{t:?}"), "TransportSecret(<redacted>)");
        let h = HoldSecret::from_bytes([7; 32]);
        assert_eq!(format!("{h:?}"), "HoldSecret(<redacted>)");
    }
}
