//! The engine's one persistent identity store (`docs/PROTOCOL.md` §3.2–§3.3).
//!
//! What it keeps:
//!
//! | Key | Where | Notes |
//! |---|---|---|
//! | Device key (P-256) | behind [`DeviceSigner`] | hardware on devices (task 14); [`SoftwareDeviceSigner`] in [`SecretStore`] item `device-key` for `synk-cli` and tests |
//! | Transport key (Ed25519 seed, iroh's `SecretKey`) | item `identity` | generated after the device key |
//! | Hold key (X25519 secret) | item `identity` | generated with the transport key |
//! | `DeviceCert`, username | item `identity` | written only once the server accepted them |
//! | Pending rotation (new transport + hold key and their signed certificate) | item `identity` | between `POST /v1/certs` being sent and accepted |
//! | Session token and expiry | item `session` | replaceable; a lost session only costs a login |
//!
//! Secrets are written through [`SecretStore`]. [`FileSecretStore`] (directory 0700,
//! files 0600, atomic replace) serves `synk-cli` and tests; the platform supplies an
//! implementation that encrypts at rest with a hardware-bound wrapping key that needs no
//! user presence (PROTOCOL §3.2). The whole identity is one item, so every change
//! (registration, rotation, reset) is a single atomic replace: a crash or a cancelled
//! unlock never leaves half-written keys behind.
//!
//! Rule from PROTOCOL §3.3: the transport and hold keys are generated after the device
//! key and deleted whenever the device key is regenerated. [`KeyStore::open`] compares
//! the stored device key with the signer's and starts over (new transport and hold keys,
//! no certificate, no username, no session) when they differ.

use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use synk_proto::ByteBuf;
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::identity::{DeviceCert, DeviceKey, Ed25519Signature, TransportKey};
use synk_proto::ids::{Nonce, RecoveryId, RecoveryToken, SessionToken};
use synk_proto::username::Username;

use crate::identity::{
    DeviceSigner, HoldSecret, IdentityError, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};

/// Item holding a [`SoftwareDeviceSigner`]'s PKCS#8 key.
pub const DEVICE_KEY_ITEM: &str = "device-key";
/// Item holding the identity document.
pub const IDENTITY_ITEM: &str = "identity";
/// Item holding the session.
pub const SESSION_ITEM: &str = "session";

const IDENTITY_VERSION: u16 = 1;

/// Key store failures. Never carries key bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyStoreError {
    /// Reading or writing a secret failed.
    #[error("key store: {0}")]
    Io(String),
    /// A stored item does not decode.
    #[error("key store item {0} is damaged")]
    Corrupt(String),
    /// Bad item name (only `a-z`, `0-9`, `-`).
    #[error("bad key store item name")]
    BadName,
    /// This device has no registered username yet.
    #[error("this device is not registered")]
    NotRegistered,
    /// This device is already registered.
    #[error("this device is already registered as @{0}")]
    AlreadyRegistered(String),
    /// Key generation or a key check failed.
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// Secret bytes read from a [`SecretStore`]. Prints as `<redacted>` and is overwritten
/// with zeros when dropped (best effort: the allocator may have copied it before).
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Wraps bytes.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes(<redacted>)")
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(|b| *b = 0);
    }
}

/// Where software secrets live. Implementations must make [`SecretStore::write`]
/// atomic (a reader sees the old value or the new one, never a mixture) and durable
/// before it returns.
///
/// The platform layer (task 14) supplies one that encrypts each item at rest with a
/// hardware-bound key that does not require user presence (Android Keystore AES-GCM;
/// macOS Keychain `…AfterFirstUnlockThisDeviceOnly`), so background work can read the
/// transport key without a prompt.
pub trait SecretStore: Send + Sync + fmt::Debug {
    /// The item, or `None` if it does not exist.
    fn read(&self, name: &str) -> Result<Option<SecretBytes>, KeyStoreError>;
    /// Creates or replaces the item.
    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError>;
    /// Deletes the item; deleting a missing item is not an error.
    fn delete(&self, name: &str) -> Result<(), KeyStoreError>;
}

fn check_name(name: &str) -> Result<(), KeyStoreError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(KeyStoreError::BadName)
    }
}

/// Secrets as files in one directory (mode 0700), one file per item (mode 0600),
/// replaced atomically (temp file, fsync, rename, directory fsync). Not encrypted:
/// for `synk-cli` and tests only.
#[derive(Debug, Clone)]
pub struct FileSecretStore {
    dir: PathBuf,
}

impl FileSecretStore {
    /// Opens (creating if needed) the directory.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, KeyStoreError> {
        let dir = dir.into();
        create_private_dir(&dir).map_err(|e| io_error("creating the key directory", &e))?;
        Ok(Self { dir })
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn io_error(what: &str, e: &io::Error) -> KeyStoreError {
    KeyStoreError::Io(format!("{what}: {e}"))
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Makes the entries of `dir` durable (creations, renames, removals).
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    match fs::File::open(dir)?.sync_all() {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Writes `bytes` to `path` atomically and durably, readable by the owner only:
/// `<path>.tmp` (mode 0600) → fsync → rename → fsync the directory.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    sync_dir(dir)
}

impl SecretStore for FileSecretStore {
    fn read(&self, name: &str) -> Result<Option<SecretBytes>, KeyStoreError> {
        check_name(name)?;
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => Ok(Some(SecretBytes(bytes))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error("reading a key item", &e)),
        }
    }

    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
        check_name(name)?;
        write_private_atomic(&self.dir.join(name), value)
            .map_err(|e| io_error("writing a key item", &e))
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        check_name(name)?;
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => sync_dir(&self.dir).map_err(|e| io_error("deleting a key item", &e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error("deleting a key item", &e)),
        }
    }
}

/// Secrets in memory (tests, one-shot runs). Nothing survives the process.
#[derive(Default)]
pub struct MemorySecretStore {
    items: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<String> = lock(&self.items).keys().cloned().collect();
        write!(f, "MemorySecretStore({names:?})")
    }
}

impl MemorySecretStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Names of the items present (tests check that nothing half-written is left).
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = lock(&self.items).keys().cloned().collect();
        names.sort();
        names
    }
}

impl SecretStore for MemorySecretStore {
    fn read(&self, name: &str) -> Result<Option<SecretBytes>, KeyStoreError> {
        check_name(name)?;
        Ok(lock(&self.items).get(name).cloned().map(SecretBytes))
    }

    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
        check_name(name)?;
        lock(&self.items).insert(name.to_owned(), value.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        check_name(name)?;
        lock(&self.items).remove(name);
        Ok(())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SoftwareDeviceSigner {
    /// The software device key kept in `secrets` (item [`DEVICE_KEY_ITEM`]), created on
    /// first use. `synk-cli` and tests only: on a device the key is in hardware.
    pub fn load_or_create(secrets: &dyn SecretStore) -> Result<Self, KeyStoreError> {
        if let Some(pkcs8) = secrets.read(DEVICE_KEY_ITEM)? {
            return Ok(Self::from_pkcs8(pkcs8.as_bytes())?);
        }
        let signer = Self::generate()?;
        secrets.write(DEVICE_KEY_ITEM, signer.pkcs8())?;
        Ok(signer)
    }
}

/// A 32-byte secret as stored (CBOR byte string).
fn secret32(b: &ByteBuf, what: &str) -> Result<[u8; 32], KeyStoreError> {
    b.0.as_slice()
        .try_into()
        .map_err(|_| KeyStoreError::Corrupt(what.to_owned()))
}

/// Transport and hold secrets plus, once signed, their certificate.
#[derive(Clone, Serialize, Deserialize)]
struct KeysDoc {
    transport: ByteBuf,
    hold: ByteBuf,
}

impl KeysDoc {
    fn generate() -> Result<Self, KeyStoreError> {
        Ok(Self::from_secrets(
            &TransportSecret::generate()?,
            &HoldSecret::generate()?,
        ))
    }

    fn from_secrets(transport: &TransportSecret, hold: &HoldSecret) -> Self {
        Self {
            transport: ByteBuf(transport.to_bytes().to_vec()),
            hold: ByteBuf(hold.to_bytes().to_vec()),
        }
    }

    fn transport(&self) -> Result<TransportSecret, KeyStoreError> {
        Ok(TransportSecret::from_bytes(secret32(
            &self.transport,
            "transport key",
        )?))
    }

    fn hold(&self) -> Result<HoldSecret, KeyStoreError> {
        Ok(HoldSecret::from_bytes(secret32(&self.hold, "hold key")?))
    }
}

/// A rotation sent to the server but not yet known to be accepted.
#[derive(Clone, Serialize, Deserialize)]
struct PendingDoc {
    keys: KeysDoc,
    cert: DeviceCert,
}

/// Item [`IDENTITY_ITEM`].
#[derive(Clone, Serialize, Deserialize)]
struct IdentityDoc {
    version: u16,
    /// The device key these keys belong to.
    device_key: DeviceKey,
    keys: KeysDoc,
    /// Set once the server accepted the registration.
    #[serde(default)]
    username: Option<Username>,
    /// The certificate the server holds for `keys` (set with `username`).
    #[serde(default)]
    cert: Option<DeviceCert>,
    #[serde(default)]
    pending: Option<PendingDoc>,
    /// An open username-recovery request for the current keys (set before the answer
    /// of `POST /v1/recover` is used for anything else, cleared in one write with
    /// whatever ends it).
    #[serde(default)]
    recovery: Option<RecoveryDoc>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RecoveryDoc {
    recovery_id: RecoveryId,
    token: RecoveryToken,
    username: Username,
    expires_at: i64,
}

/// An open username-recovery request of this device (`docs/PROTOCOL.md` §8). The token
/// prints redacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecovery {
    /// For status calls and the dashboard.
    pub recovery_id: RecoveryId,
    /// The claim secret.
    pub token: RecoveryToken,
    /// The username being recovered.
    pub username: Username,
    /// Unix seconds after which the server drops an unanswered request.
    pub expires_at: i64,
}

impl From<&RecoveryDoc> for PendingRecovery {
    fn from(d: &RecoveryDoc) -> Self {
        Self {
            recovery_id: d.recovery_id,
            token: d.token,
            username: d.username.clone(),
            expires_at: d.expires_at,
        }
    }
}

/// Item [`SESSION_ITEM`].
#[derive(Clone, Serialize, Deserialize)]
struct SessionDoc {
    token: SessionToken,
    expires_at: i64,
}

/// A server session (bearer token, Unix-seconds expiry). The token prints redacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Bearer token.
    pub token: SessionToken,
    /// Unix seconds.
    pub expires_at: i64,
}

struct Inner {
    secrets: Arc<dyn SecretStore>,
    signer: Arc<dyn DeviceSigner>,
    doc: Mutex<IdentityDoc>,
    session: Mutex<Option<Session>>,
}

/// Which key pair signs a login: the current one or a pending rotation's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeySlot {
    Current,
    Pending,
}

/// This device's identity: device signer, transport and hold keys, certificate,
/// username, and session. Cheap to clone (shared state).
#[derive(Clone)]
pub struct KeyStore(Arc<Inner>);

impl fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let doc = lock(&self.0.doc);
        write!(
            f,
            "KeyStore(device {:?}, username {:?}, generation {:?})",
            doc.device_key,
            doc.username.as_ref().map(Username::as_str),
            doc.cert.as_ref().map(|c| c.generation)
        )
    }
}

impl KeyStore {
    /// Opens the identity for `signer`'s device key. Creates the transport and hold keys
    /// if there are none, and starts over (new keys, no registration, no session) if
    /// they belong to another device key (the device key was regenerated).
    pub fn open(
        secrets: Arc<dyn SecretStore>,
        signer: Arc<dyn DeviceSigner>,
    ) -> Result<Self, KeyStoreError> {
        let device_key = signer.device_key();
        let stored: Option<IdentityDoc> = match secrets.read(IDENTITY_ITEM)? {
            Some(bytes) => Some(
                from_cbor(bytes.as_bytes())
                    .map_err(|_| KeyStoreError::Corrupt(IDENTITY_ITEM.into()))?,
            ),
            None => None,
        };
        let doc = match stored {
            Some(doc) if doc.device_key == device_key => doc,
            other => {
                if other.is_some() {
                    // Keys of an older device key are useless (no contact accepts a cert
                    // under a new device key) and must not outlive it.
                    secrets.delete(SESSION_ITEM)?;
                }
                let doc = IdentityDoc {
                    version: IDENTITY_VERSION,
                    device_key,
                    keys: KeysDoc::generate()?,
                    username: None,
                    cert: None,
                    pending: None,
                    recovery: None,
                };
                write_doc(secrets.as_ref(), IDENTITY_ITEM, &doc)?;
                doc
            }
        };
        let session = match secrets.read(SESSION_ITEM)? {
            Some(bytes) => from_cbor::<SessionDoc>(bytes.as_bytes())
                .ok()
                .map(|s| Session {
                    token: s.token,
                    expires_at: s.expires_at,
                }),
            None => None,
        };
        // A stored certificate must still match the keys (damaged or foreign items).
        if let Some(cert) = &doc.cert {
            LocalIdentity::from_parts(doc.keys.transport()?, cert.clone())
                .map_err(|_| KeyStoreError::Corrupt(IDENTITY_ITEM.into()))?;
        }
        Ok(Self(Arc::new(Inner {
            secrets,
            signer,
            doc: Mutex::new(doc),
            session: Mutex::new(session),
        })))
    }

    /// Deletes every item of this identity, including a software device key. For a
    /// device key reported as permanently invalidated, and for "reset this device".
    pub fn wipe(secrets: &dyn SecretStore) -> Result<(), KeyStoreError> {
        secrets.delete(SESSION_ITEM)?;
        secrets.delete(IDENTITY_ITEM)?;
        secrets.delete(DEVICE_KEY_ITEM)
    }

    /// The device key.
    pub fn device_key(&self) -> DeviceKey {
        lock(&self.0.doc).device_key
    }

    /// The device-key signer.
    pub fn signer(&self) -> Arc<dyn DeviceSigner> {
        self.0.signer.clone()
    }

    /// The registered username, if registered.
    pub fn username(&self) -> Option<Username> {
        lock(&self.0.doc).username.clone()
    }

    /// The certificate the server holds, if registered.
    pub fn cert(&self) -> Option<DeviceCert> {
        lock(&self.0.doc).cert.clone()
    }

    /// True once registration succeeded.
    pub fn is_registered(&self) -> bool {
        lock(&self.0.doc).cert.is_some()
    }

    /// The current transport key.
    pub fn transport_key(&self) -> Result<TransportKey, KeyStoreError> {
        Ok(lock(&self.0.doc).keys.transport()?.public()?)
    }

    /// The current hold secret (held route, task 10).
    pub fn hold_secret(&self) -> Result<HoldSecret, KeyStoreError> {
        lock(&self.0.doc).keys.hold()
    }

    /// The network identity for [`crate::EngineConfig`]: transport secret and
    /// certificate. Needs a registration.
    pub fn identity(&self) -> Result<LocalIdentity, KeyStoreError> {
        let doc = lock(&self.0.doc);
        let cert = doc.cert.clone().ok_or(KeyStoreError::NotRegistered)?;
        Ok(LocalIdentity::from_parts(doc.keys.transport()?, cert)?)
    }

    /// An identity for use without a server (`synk-cli` card mode, tests): the current
    /// keys certified at generation 1 by the software device key `signer`, which must be
    /// this store's device key. A registered device uses [`KeyStore::identity`].
    pub fn offline_identity(
        &self,
        signer: &SoftwareDeviceSigner,
    ) -> Result<LocalIdentity, KeyStoreError> {
        use crate::identity::DeviceSigner as _;
        if signer.device_key() != self.device_key() {
            return Err(IdentityError::CertMismatch.into());
        }
        let (transport, hold) = self.current_secrets()?;
        let issued_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        Ok(LocalIdentity::certify(
            signer, transport, &hold, 1, issued_at,
        )?)
    }

    /// The stored session, if any (it may have expired).
    pub fn session(&self) -> Option<Session> {
        lock(&self.0.session).clone()
    }

    pub(crate) fn save_session(&self, session: Session) -> Result<(), KeyStoreError> {
        let doc = SessionDoc {
            token: session.token,
            expires_at: session.expires_at,
        };
        write_doc(self.0.secrets.as_ref(), SESSION_ITEM, &doc)?;
        *lock(&self.0.session) = Some(session);
        Ok(())
    }

    /// Forgets the session (expired or refused).
    pub(crate) fn clear_session(&self, stale: &SessionToken) -> Result<(), KeyStoreError> {
        let mut current = lock(&self.0.session);
        if current.as_ref().is_some_and(|s| s.token == *stale) {
            *current = None;
            self.0.secrets.delete(SESSION_ITEM)?;
        }
        Ok(())
    }

    /// The transport key of `slot` and its signature over `message` (login).
    pub(crate) fn sign_login(
        &self,
        slot: KeySlot,
        message_for: impl FnOnce(&TransportKey) -> Vec<u8>,
    ) -> Result<Option<(TransportKey, Ed25519Signature)>, KeyStoreError> {
        let transport = {
            let doc = lock(&self.0.doc);
            match slot {
                KeySlot::Current => doc.keys.transport()?,
                KeySlot::Pending => match &doc.pending {
                    Some(p) => p.keys.transport()?,
                    None => return Ok(None),
                },
            }
        };
        let key = transport.public()?;
        let sig = transport.sign(&message_for(&key))?;
        Ok(Some((key, sig)))
    }

    /// The current transport and hold secrets (the registration certificate certifies
    /// them).
    pub(crate) fn current_secrets(&self) -> Result<(TransportSecret, HoldSecret), KeyStoreError> {
        let doc = lock(&self.0.doc);
        Ok((doc.keys.transport()?, doc.keys.hold()?))
    }

    /// Records a registration the server accepted. One atomic write.
    pub(crate) fn finish_registration(
        &self,
        username: Username,
        cert: DeviceCert,
    ) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        LocalIdentity::from_parts(doc.keys.transport()?, cert.clone())?;
        let mut next = doc.clone();
        next.username = Some(username);
        next.cert = Some(cert);
        next.pending = None;
        next.recovery = None;
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }

    /// Before `POST /v1/certs`: keeps the new keys and their signed certificate, so a
    /// crash after the server accepted them is recovered at the next login.
    pub(crate) fn save_pending(
        &self,
        transport: &TransportSecret,
        hold: &HoldSecret,
        cert: DeviceCert,
    ) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        if doc.cert.is_none() {
            return Err(KeyStoreError::NotRegistered);
        }
        LocalIdentity::from_parts(transport.clone(), cert.clone())?;
        let mut next = doc.clone();
        next.pending = Some(PendingDoc {
            keys: KeysDoc::from_secrets(transport, hold),
            cert,
        });
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }

    /// The server holds the pending certificate: it becomes current, the old keys are
    /// deleted. One atomic write.
    pub(crate) fn promote_pending(&self) -> Result<Option<DeviceCert>, KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        let Some(pending) = doc.pending.clone() else {
            return Ok(None);
        };
        let mut next = doc.clone();
        next.keys = pending.keys;
        next.cert = Some(pending.cert.clone());
        next.pending = None;
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(Some(pending.cert))
    }

    /// The server refused or never saw the pending certificate: drop it.
    pub(crate) fn drop_pending(&self) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        if doc.pending.is_none() {
            return Ok(());
        }
        let mut next = doc.clone();
        next.pending = None;
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }

    /// The pending certificate, if a rotation is in flight.
    pub(crate) fn pending_cert(&self) -> Option<DeviceCert> {
        lock(&self.0.doc).pending.as_ref().map(|p| p.cert.clone())
    }

    /// The open recovery request, if any.
    pub fn pending_recovery(&self) -> Option<PendingRecovery> {
        lock(&self.0.doc)
            .recovery
            .as_ref()
            .map(PendingRecovery::from)
    }

    /// Keeps the server's answer to `POST /v1/recover`. One atomic write; an unregistered
    /// device only (a recovery replaces the keys of a lost registration).
    pub(crate) fn save_recovery(&self, r: PendingRecovery) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        if doc.cert.is_some() {
            return Err(KeyStoreError::Io("device is already registered".into()));
        }
        let mut next = doc.clone();
        next.recovery = Some(RecoveryDoc {
            recovery_id: r.recovery_id,
            token: r.token,
            username: r.username,
            expires_at: r.expires_at,
        });
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }

    /// The request ended without a username (rejected, closed, cancelled): forgets it
    /// and replaces the transport and hold keys it carried, so keys the server may
    /// still have on file are never used again. One atomic write. The device key stays
    /// (it lives in hardware).
    pub(crate) fn end_recovery_unused(&self) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        if doc.recovery.is_none() {
            return Ok(());
        }
        let mut next = doc.clone();
        next.recovery = None;
        next.keys = KeysDoc::generate()?;
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }

    /// Updates the stored certificate to the one the server reports for the current
    /// keys (same keys, e.g. after a restore). Ignored when it certifies other keys.
    pub(crate) fn adopt_server_cert(&self, cert: &DeviceCert) -> Result<(), KeyStoreError> {
        let mut doc = lock(&self.0.doc);
        if doc.cert.as_ref() == Some(cert)
            || LocalIdentity::from_parts(doc.keys.transport()?, cert.clone()).is_err()
            || cert.hold_key != doc.keys.hold()?.public()
        {
            return Ok(());
        }
        let mut next = doc.clone();
        next.cert = Some(cert.clone());
        write_doc(self.0.secrets.as_ref(), IDENTITY_ITEM, &next)?;
        *doc = next;
        Ok(())
    }
}

/// Fresh transport and hold secrets for a rotation (not stored yet).
pub(crate) fn new_secrets() -> Result<(TransportSecret, HoldSecret), KeyStoreError> {
    Ok((TransportSecret::generate()?, HoldSecret::generate()?))
}

fn write_doc<T: Serialize>(
    secrets: &dyn SecretStore,
    name: &str,
    doc: &T,
) -> Result<(), KeyStoreError> {
    let bytes = to_cbor(doc).map_err(|e| KeyStoreError::Io(e.to_string()))?;
    secrets.write(name, &bytes)
}

/// The nonce is only an input of the login signature; kept here so the link does not
/// need to know the layout.
pub(crate) fn login_message(nonce: &Nonce, key: &TransportKey) -> Vec<u8> {
    synk_proto::identity::login_proof_bytes(nonce, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let bytes: [u8; 8] = crate::identity::random_bytes().expect("rng");
            let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let dir = std::env::temp_dir().join(format!("synk-keystore-{tag}-{name}"));
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn software(secrets: &dyn SecretStore) -> Arc<dyn DeviceSigner> {
        Arc::new(SoftwareDeviceSigner::load_or_create(secrets).expect("signer"))
    }

    #[test]
    fn file_store_is_private_atomic_and_rejects_bad_names() {
        let tmp = TempDir::new("file");
        let store = FileSecretStore::open(tmp.0.join("keys")).expect("open");
        store.write("a-1", b"one").expect("write");
        store.write("a-1", b"two").expect("replace");
        assert_eq!(
            store.read("a-1").expect("read").expect("some").as_bytes(),
            b"two"
        );
        assert!(store.read("missing").expect("read").is_none());
        store.delete("a-1").expect("delete");
        store.delete("a-1").expect("delete twice");
        assert_eq!(store.write("../x", b"no"), Err(KeyStoreError::BadName));
        assert_eq!(store.write("A", b"no"), Err(KeyStoreError::BadName));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            store.write("p", b"x").expect("write");
            let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&tmp.0.join("keys")), 0o700);
            assert_eq!(mode(&tmp.0.join("keys/p")), 0o600);
        }
        // No temp file is left behind.
        let names: Vec<_> = fs::read_dir(tmp.0.join("keys"))
            .expect("list")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("p")]);
    }

    #[test]
    fn keys_survive_reopen_and_are_regenerated_with_the_device_key() {
        let tmp = TempDir::new("reopen");
        let secrets: Arc<dyn SecretStore> = Arc::new(FileSecretStore::open(&tmp.0).expect("open"));
        let ks = KeyStore::open(secrets.clone(), software(secrets.as_ref())).expect("keystore");
        let transport = ks.transport_key().expect("tk");
        assert!(!ks.is_registered());
        assert_eq!(ks.identity().err(), Some(KeyStoreError::NotRegistered));
        ks.save_session(Session {
            token: SessionToken([5; 32]),
            expires_at: 10,
        })
        .expect("session");
        drop(ks);

        let again = KeyStore::open(secrets.clone(), software(secrets.as_ref())).expect("again");
        assert_eq!(again.transport_key().expect("tk"), transport);
        assert_eq!(again.session().map(|s| s.expires_at), Some(10));

        // A new device key: the old transport/hold keys and the session are gone.
        secrets.delete(DEVICE_KEY_ITEM).expect("delete device key");
        let fresh = KeyStore::open(secrets.clone(), software(secrets.as_ref())).expect("fresh");
        assert_ne!(fresh.transport_key().expect("tk"), transport);
        assert!(fresh.session().is_none());
        assert!(secrets.read(SESSION_ITEM).expect("read").is_none());
    }

    #[test]
    fn registration_and_rotation_are_single_atomic_updates() {
        let secrets = Arc::new(MemorySecretStore::new());
        let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
        let ks = KeyStore::open(secrets.clone(), signer.clone()).expect("keystore");
        let (t, h) = ks.current_secrets().expect("secrets");
        let id = LocalIdentity::certify(&signer, t, &h, 1, 5).expect("cert");
        let name = Username::parse("alice").expect("name");
        ks.finish_registration(name.clone(), id.cert().clone())
            .expect("register");
        assert_eq!(ks.username(), Some(name));
        assert!(ks.identity().is_ok());

        // Rotation: pending first, then promoted.
        let (t2, h2) = new_secrets().expect("new");
        let id2 = LocalIdentity::certify(&signer, t2.clone(), &h2, 2, 6).expect("cert2");
        ks.save_pending(&t2, &h2, id2.cert().clone())
            .expect("pending");
        assert_eq!(ks.cert().map(|c| c.generation), Some(1));
        let reopened = KeyStore::open(secrets.clone(), signer.clone()).expect("reopen");
        assert_eq!(reopened.pending_cert().map(|c| c.generation), Some(2));
        reopened.promote_pending().expect("promote");
        assert_eq!(reopened.cert().map(|c| c.generation), Some(2));
        assert_eq!(
            reopened.transport_key().expect("tk"),
            t2.public().expect("pub")
        );
        assert!(reopened.pending_cert().is_none());

        // A certificate for other keys is refused.
        let other = LocalIdentity::certify(
            &signer,
            TransportSecret::generate().expect("t"),
            &HoldSecret::generate().expect("h"),
            3,
            7,
        )
        .expect("other");
        assert!(
            reopened
                .finish_registration(Username::parse("alice").expect("n"), other.cert().clone())
                .is_err()
        );
        assert_eq!(reopened.cert().map(|c| c.generation), Some(2));
        assert_eq!(secrets.names(), vec!["identity".to_string()]);
    }

    /// A store that fails the next write (a crash before the rename): the old content
    /// must stay.
    #[derive(Debug)]
    struct FailingWrites {
        inner: MemorySecretStore,
        fail: std::sync::atomic::AtomicBool,
    }

    impl SecretStore for FailingWrites {
        fn read(&self, name: &str) -> Result<Option<SecretBytes>, KeyStoreError> {
            self.inner.read(name)
        }
        fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(KeyStoreError::Io("injected crash".into()));
            }
            self.inner.write(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
            self.inner.delete(name)
        }
    }

    fn recovery(name: &str) -> PendingRecovery {
        PendingRecovery {
            recovery_id: RecoveryId([1; 16]),
            token: RecoveryToken([2; 32]),
            username: Username::parse(name).expect("name"),
            expires_at: 99,
        }
    }

    #[test]
    fn a_pending_recovery_is_durable_atomic_and_ends_with_new_keys() {
        let secrets = Arc::new(FailingWrites {
            inner: MemorySecretStore::new(),
            fail: false.into(),
        });
        let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
        let ks = KeyStore::open(secrets.clone(), signer.clone()).expect("keystore");
        let keys = ks.transport_key().expect("tk");
        assert_eq!(ks.pending_recovery(), None);

        // A crash while storing the answer leaves nothing half-written: the same keys,
        // no record, in memory and on disk.
        secrets
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(ks.save_recovery(recovery("alice")).is_err());
        secrets
            .fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(ks.pending_recovery(), None);
        let reopened = KeyStore::open(secrets.clone(), signer.clone()).expect("reopen");
        assert_eq!(reopened.pending_recovery(), None);
        assert_eq!(reopened.transport_key().expect("tk"), keys);

        // Stored: survives a restart, with the same keys the server was given.
        ks.save_recovery(recovery("alice")).expect("save");
        let reopened = KeyStore::open(secrets.clone(), signer.clone()).expect("reopen");
        assert_eq!(reopened.pending_recovery(), Some(recovery("alice")));
        assert_eq!(reopened.transport_key().expect("tk"), keys);
        assert!(!reopened.is_registered());
        // The token never prints.
        assert!(!format!("{:?}", reopened.pending_recovery()).contains("02, 02"));
        assert!(format!("{:?}", recovery("alice")).contains("redacted"));

        // A crash while ending it leaves the request (still resolvable).
        secrets
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(reopened.end_recovery_unused().is_err());
        secrets
            .fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(reopened.pending_recovery(), Some(recovery("alice")));
        assert_eq!(reopened.transport_key().expect("tk"), keys);

        // Ended without a username: record gone, unused keys replaced.
        reopened.end_recovery_unused().expect("end");
        assert_eq!(reopened.pending_recovery(), None);
        assert_ne!(reopened.transport_key().expect("tk"), keys);
        let again = KeyStore::open(secrets.clone(), signer.clone()).expect("reopen");
        assert_eq!(again.pending_recovery(), None);
        assert_eq!(
            again.transport_key().expect("tk"),
            reopened.transport_key().expect("tk")
        );

        // An approval registers and clears the record in the same write.
        again.save_recovery(recovery("alice")).expect("save");
        let (t, h) = again.current_secrets().expect("secrets");
        let id = LocalIdentity::certify(&signer, t, &h, 1, 5).expect("cert");
        again
            .finish_registration(Username::parse("alice").expect("n"), id.cert().clone())
            .expect("register");
        assert_eq!(again.pending_recovery(), None);
        // A registered device cannot start a recovery.
        assert!(again.save_recovery(recovery("bob")).is_err());
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let secrets = Arc::new(MemorySecretStore::new());
        let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
        let ks = KeyStore::open(secrets.clone(), signer).expect("keystore");
        ks.save_session(Session {
            token: SessionToken([0xab; 32]),
            expires_at: 1,
        })
        .expect("session");
        let text = format!("{ks:?} {:?} {:?}", ks.session(), secrets);
        assert!(!text.contains("abab"), "{text}");
        assert!(!text.to_lowercase().contains("q6ur"), "{text}");
        let bytes = SecretBytes::new(vec![1, 2, 3]);
        assert_eq!(format!("{bytes:?}"), "SecretBytes(<redacted>)");
    }
}
