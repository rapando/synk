//! Device signer and secret store for the engine.
//!
//! **Platform keys** (release builds): the hardware device key and the hardware-bound
//! wrapping key live in native code (task 14), so Rust calls *out* to Dart through
//! four callbacks ([`DartKeys`]): `device_key(create)`, `sign(request)`, `wrap(bytes)`,
//! `unwrap(bytes)`. [`DartSigner`] implements [`DeviceSigner`] with `sign`;
//! [`WrappedSecretStore`] implements [`SecretStore`] by keeping each item wrapped
//! (encrypted by the platform key, which needs no user presence) in a file under the
//! app data directory, and the unwrapped items in memory after start.
//!
//! The callbacks belong to one Dart isolate. When it dies and a new one calls `init`
//! again, [`CallbackSlot::replace`] installs the new callbacks; a call that was waiting
//! on the old isolate ends as "unavailable" at once instead of hanging.
//!
//! **Software keys** (development and tests only, INSECURE): a P-256 key and the other
//! secrets in plain files (0600) via [`synk_core::FileSecretStore`] and
//! [`SoftwareDeviceSigner`]. Compiled out of release builds unless the
//! `insecure-dev-keys` feature is on (see [`SOFTWARE_KEYS_AVAILABLE`]).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use flutter_rust_bridge::DartFnFuture;
use synk_core::keystore::SecretBytes;
use synk_core::{
    DeviceSigner, FileSecretStore, KeyStoreError, SecretStore, SignError, SignFuture, SignPurpose,
};
use synk_proto::identity::{DeviceKey, EcdsaSignature};
use tokio::sync::watch;

use super::runtime::block_on_engine;
use crate::api::types::{
    DeviceKeyAnswer, DeviceKeyState, SecretAnswer, SecretOutcome, SignAnswer, SignOutcome,
    SignPurposeKind, SignRequest, SynkError, SynkErrorCode,
};

/// Software keys exist in debug builds, or with the `insecure-dev-keys` feature.
pub(crate) const SOFTWARE_KEYS_AVAILABLE: bool =
    cfg!(any(debug_assertions, feature = "insecure-dev-keys"));

/// How long an unlock prompt may take.
const SIGN_TIMEOUT: Duration = Duration::from_secs(600);
/// Device-key look-up or creation (creation may prompt).
const DEVICE_KEY_TIMEOUT: Duration = Duration::from_secs(120);
/// Wrapping and unwrapping (no prompt).
const WRAP_TIMEOUT: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl fmt::Debug for SecretAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretAnswer")
            .field("outcome", &self.outcome)
            .field("bytes", &self.bytes.as_ref().map(|_| "<redacted>"))
            .field("detail", &self.detail)
            .finish()
    }
}

type DeviceKeyFn = dyn Fn(bool) -> DartFnFuture<DeviceKeyAnswer> + Send + Sync;
type SignFn = dyn Fn(SignRequest) -> DartFnFuture<SignAnswer> + Send + Sync;
type SecretFn = dyn Fn(Vec<u8>) -> DartFnFuture<SecretAnswer> + Send + Sync;

/// The Dart callbacks of one isolate.
pub(crate) struct DartKeys {
    pub device_key: Box<DeviceKeyFn>,
    pub sign: Box<SignFn>,
    pub wrap: Box<SecretFn>,
    pub unwrap: Box<SecretFn>,
}

impl fmt::Debug for DartKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DartKeys")
    }
}

/// Why a callback gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallError {
    /// No isolate attached, or it was replaced while waiting.
    Detached,
    TimedOut,
    /// The Dart callback threw.
    Failed,
}

impl CallError {
    fn text(self) -> &'static str {
        match self {
            CallError::Detached => "the app is not attached",
            CallError::TimedOut => "the app did not answer in time",
            CallError::Failed => "the platform key call failed",
        }
    }
}

/// The current isolate's callbacks, replaceable on re-attach.
#[derive(Debug)]
pub(crate) struct CallbackSlot {
    current: Mutex<Option<Arc<DartKeys>>>,
    generation: watch::Sender<u64>,
}

impl CallbackSlot {
    pub(crate) fn new(keys: DartKeys) -> Self {
        Self {
            current: Mutex::new(Some(Arc::new(keys))),
            generation: watch::channel(0).0,
        }
    }

    /// Installs a new isolate's callbacks; calls waiting on the old ones end now.
    pub(crate) fn replace(&self, keys: Option<DartKeys>) {
        *lock(&self.current) = keys.map(Arc::new);
        self.generation.send_modify(|g| *g += 1);
    }

    /// Calls a callback on the engine runtime, isolating a panic (a Dart exception in
    /// a callback the generated code treats as infallible), bounded by `timeout`.
    pub(crate) async fn call<T: Send + 'static>(
        &self,
        make: impl FnOnce(&DartKeys) -> DartFnFuture<T>,
        timeout: Duration,
    ) -> Result<T, CallError> {
        let keys = lock(&self.current).clone().ok_or(CallError::Detached)?;
        let mut gen_rx = self.generation.subscribe();
        let start = *gen_rx.borrow_and_update();
        let mut task = tokio::spawn(make(&keys));
        let out = tokio::select! {
            r = &mut task => r.map_err(|_| CallError::Failed),
            _ = gen_rx.wait_for(|g| *g != start) => Err(CallError::Detached),
            () = tokio::time::sleep(timeout) => Err(CallError::TimedOut),
        };
        task.abort();
        out
    }

    /// The device key: `Ok(None)` if there is none (and `create` is false).
    pub(crate) async fn device_key(&self, create: bool) -> Result<Option<DeviceKey>, SynkError> {
        let answer = self
            .call(|k| (k.device_key)(create), DEVICE_KEY_TIMEOUT)
            .await
            .map_err(|e| SynkError::new(SynkErrorCode::KeyUnavailable, e.text()))?;
        let detail = answer.detail.unwrap_or_default();
        match answer.state {
            DeviceKeyState::Ready => {
                let bytes = answer.public_key.unwrap_or_default();
                let key: [u8; DeviceKey::LEN] = bytes.as_slice().try_into().map_err(|_| {
                    SynkError::new(
                        SynkErrorCode::SignerFailed,
                        "the device key is not a 65-byte uncompressed P-256 key",
                    )
                })?;
                Ok(Some(DeviceKey(key)))
            }
            DeviceKeyState::Missing if !create => Ok(None),
            DeviceKeyState::Missing => Err(SynkError::new(
                SynkErrorCode::KeyStore,
                format!("the device key could not be created: {detail}"),
            )),
            DeviceKeyState::Invalidated => Err(SynkError::new(
                SynkErrorCode::KeyInvalidated,
                "the device key is permanently invalidated",
            )),
            DeviceKeyState::Unavailable => Err(SynkError::new(
                SynkErrorCode::KeyUnavailable,
                format!("the device key is not available: {detail}"),
            )),
            // Not a missing screen lock: the platform failed (e.g. a Keychain status).
            DeviceKeyState::Failed => Err(SynkError::new(
                SynkErrorCode::KeyStore,
                if create {
                    format!("the device key could not be created: {detail}")
                } else {
                    format!("the device key could not be read: {detail}")
                },
            )),
        }
    }
}

/// [`DeviceSigner`] backed by the Dart `sign` callback.
pub(crate) struct DartSigner {
    slot: Arc<CallbackSlot>,
    key: DeviceKey,
}

impl DartSigner {
    pub(crate) fn new(slot: Arc<CallbackSlot>, key: DeviceKey) -> Self {
        Self { slot, key }
    }
}

/// Maps a `sign` answer; `count` signatures were asked for.
pub(crate) fn sign_answer(
    answer: SignAnswer,
    count: usize,
) -> Result<Vec<EcdsaSignature>, SignError> {
    let detail = answer.detail.unwrap_or_default();
    match answer.outcome {
        SignOutcome::Signed => {
            if answer.signatures.len() != count {
                return Err(SignError::Failed("wrong number of signatures".into()));
            }
            answer
                .signatures
                .into_iter()
                .map(|der| {
                    EcdsaSignature::from_der(der)
                        .map_err(|_| SignError::Failed("not a DER ECDSA signature".into()))
                })
                .collect()
        }
        SignOutcome::Cancelled => Err(SignError::Cancelled),
        SignOutcome::Invalidated => Err(SignError::KeyInvalidated),
        SignOutcome::Unavailable => Err(SignError::Unavailable(detail)),
        SignOutcome::Failed => Err(SignError::Failed(detail)),
    }
}

impl DeviceSigner for DartSigner {
    fn device_key(&self) -> DeviceKey {
        self.key
    }

    fn sign(&self, purpose: SignPurpose, messages: Vec<Vec<u8>>) -> SignFuture<'_> {
        let request = SignRequest {
            purpose: match purpose {
                SignPurpose::Register => SignPurposeKind::Register,
                SignPurpose::RotateKeys => SignPurposeKind::RotateKeys,
            },
            messages,
        };
        let count = request.messages.len();
        Box::pin(async move {
            match self.slot.call(|k| (k.sign)(request), SIGN_TIMEOUT).await {
                Ok(answer) => sign_answer(answer, count),
                Err(e) => Err(SignError::Unavailable(e.text().into())),
            }
        })
    }
}

/// [`SecretStore`] that keeps items wrapped by the platform key in files
/// (`<dir>/<item>`, 0600, atomic replace) and unwrapped in memory.
pub(crate) struct WrappedSecretStore {
    files: FileSecretStore,
    slot: Arc<CallbackSlot>,
    items: Mutex<HashMap<String, Vec<u8>>>,
}

impl fmt::Debug for WrappedSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WrappedSecretStore({})", self.files.dir().display())
    }
}

fn secret_error(answer: &SecretAnswer, what: &str) -> KeyStoreError {
    let detail = answer.detail.clone().unwrap_or_default();
    KeyStoreError::Io(format!("{what} failed ({:?}): {detail}", answer.outcome))
}

impl WrappedSecretStore {
    /// Opens `dir` and unwraps every item through Dart. An item whose wrapping key is
    /// gone for good is deleted (it can never be read again); a wrapping key that is
    /// only unavailable now fails the open, so nothing is lost.
    pub(crate) async fn open(dir: &Path, slot: Arc<CallbackSlot>) -> Result<Self, SynkError> {
        let files = FileSecretStore::open(dir).map_err(|e| super::errors::key_store(&e))?;
        let mut items = HashMap::new();
        let names: Vec<String> = std::fs::read_dir(dir)
            .map_err(|e| SynkError::new(SynkErrorCode::KeyStore, e.to_string()))?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| !n.ends_with(".tmp"))
            .collect();
        for name in names {
            let Ok(Some(wrapped)) = files.read(&name) else {
                continue;
            };
            let bytes = wrapped.as_bytes().to_vec();
            let answer = slot
                .call(move |k| (k.unwrap)(bytes), WRAP_TIMEOUT)
                .await
                .map_err(|e| SynkError::new(SynkErrorCode::KeyUnavailable, e.text()))?;
            match answer.outcome {
                SecretOutcome::Ok => {
                    items.insert(name, answer.bytes.unwrap_or_default());
                }
                SecretOutcome::Invalidated => {
                    tracing::warn!("a wrapped key item can no longer be unwrapped; deleting it");
                    let _ = files.delete(&name);
                }
                SecretOutcome::Unavailable => {
                    return Err(SynkError::new(
                        SynkErrorCode::KeyUnavailable,
                        "the key store is locked; try again after unlocking the device",
                    ));
                }
                SecretOutcome::Failed => {
                    return Err(super::errors::key_store(&secret_error(
                        &answer,
                        "unwrapping",
                    )));
                }
            }
        }
        Ok(Self {
            files,
            slot,
            items: Mutex::new(items),
        })
    }
}

impl SecretStore for WrappedSecretStore {
    fn read(&self, name: &str) -> Result<Option<SecretBytes>, KeyStoreError> {
        Ok(lock(&self.items).get(name).cloned().map(SecretBytes::new))
    }

    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
        let slot = self.slot.clone();
        let plain = value.to_vec();
        let answer = block_on_engine(
            async move { slot.call(move |k| (k.wrap)(plain), WRAP_TIMEOUT).await },
            WRAP_TIMEOUT + Duration::from_secs(1),
        )
        .unwrap_or(Err(CallError::TimedOut))
        .map_err(|e| KeyStoreError::Io(format!("wrapping a key item: {}", e.text())))?;
        match (&answer.outcome, &answer.bytes) {
            (SecretOutcome::Ok, Some(wrapped)) => {
                self.files.write(name, wrapped)?;
                lock(&self.items).insert(name.to_owned(), value.to_vec());
                Ok(())
            }
            _ => Err(secret_error(&answer, "wrapping")),
        }
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        self.files.delete(name)?;
        lock(&self.items).remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use synk_core::{KeyStore, SoftwareDeviceSigner};

    use super::*;

    /// Test callbacks: XOR "wrapping", a software P-256 key, and switches.
    struct Fake {
        signer: SoftwareDeviceSigner,
        unwrap_unavailable: std::sync::atomic::AtomicBool,
        sign_outcome: Mutex<SignOutcome>,
        signs: AtomicUsize,
    }

    fn xor(b: &[u8]) -> Vec<u8> {
        b.iter().map(|x| x ^ 0x5a).collect()
    }

    fn keys(fake: Arc<Fake>, hang_sign: bool) -> DartKeys {
        let (f1, f2, f3) = (fake.clone(), fake.clone(), fake);
        DartKeys {
            device_key: Box::new(move |_create| {
                let key = f1.signer.device_key().0.to_vec();
                Box::pin(async move {
                    DeviceKeyAnswer {
                        state: DeviceKeyState::Ready,
                        public_key: Some(key),
                        detail: None,
                    }
                })
            }),
            sign: Box::new(move |req: SignRequest| {
                f2.signs.fetch_add(1, Ordering::SeqCst);
                let outcome = *lock(&f2.sign_outcome);
                let sigs: Vec<Vec<u8>> = req
                    .messages
                    .iter()
                    .map(|m| f2.signer.sign_now(m).expect("sign").as_der().to_vec())
                    .collect();
                Box::pin(async move {
                    if hang_sign {
                        std::future::pending::<()>().await;
                    }
                    SignAnswer {
                        outcome,
                        signatures: sigs,
                        detail: None,
                    }
                })
            }),
            wrap: Box::new(|b: Vec<u8>| {
                Box::pin(async move {
                    SecretAnswer {
                        outcome: SecretOutcome::Ok,
                        bytes: Some(xor(&b)),
                        detail: None,
                    }
                })
            }),
            unwrap: Box::new(move |b: Vec<u8>| {
                let unavailable = f3.unwrap_unavailable.load(Ordering::SeqCst);
                Box::pin(async move {
                    if unavailable {
                        SecretAnswer {
                            outcome: SecretOutcome::Unavailable,
                            bytes: None,
                            detail: Some("locked".into()),
                        }
                    } else {
                        SecretAnswer {
                            outcome: SecretOutcome::Ok,
                            bytes: Some(xor(&b)),
                            detail: None,
                        }
                    }
                })
            }),
        }
    }

    fn fake() -> Arc<Fake> {
        Arc::new(Fake {
            signer: SoftwareDeviceSigner::generate().expect("key"),
            unwrap_unavailable: std::sync::atomic::AtomicBool::new(false),
            sign_outcome: Mutex::new(SignOutcome::Signed),
            signs: AtomicUsize::new(0),
        })
    }

    fn temp_dir() -> std::path::PathBuf {
        let n: u64 = rand_u64();
        std::env::temp_dir().join(format!("synk-ffi-keys-{n:016x}"))
    }

    fn rand_u64() -> u64 {
        u64::from_be_bytes(synk_core::identity::random_bytes().expect("rng"))
    }

    #[test]
    fn wrapped_items_survive_a_restart_and_are_never_stored_plain() {
        crate::app::runtime::runtime().block_on(async {
            let dir = temp_dir();
            let f = fake();
            let slot = Arc::new(CallbackSlot::new(keys(f.clone(), false)));
            let key = slot.device_key(false).await.expect("key").expect("ready");
            let store = Arc::new(
                WrappedSecretStore::open(&dir, slot.clone())
                    .await
                    .expect("open"),
            );
            let signer = Arc::new(DartSigner::new(slot.clone(), key));
            let ks = KeyStore::open(store.clone(), signer.clone()).expect("keystore");
            let transport = ks.transport_key().expect("transport");
            // On disk only the wrapped form.
            let on_disk = std::fs::read(dir.join("identity")).expect("file");
            let plain = store.read("identity").expect("read").expect("item");
            assert_eq!(on_disk, xor(plain.as_bytes()));
            drop(ks);

            // A new process: items are unwrapped again, the same keys come back.
            let store2 = Arc::new(
                WrappedSecretStore::open(&dir, slot.clone())
                    .await
                    .expect("reopen"),
            );
            let ks2 = KeyStore::open(store2, signer).expect("keystore");
            assert_eq!(ks2.transport_key().expect("transport"), transport);

            // A locked wrapping key fails the open instead of losing the identity.
            f.unwrap_unavailable.store(true, Ordering::SeqCst);
            let locked = WrappedSecretStore::open(&dir, slot).await;
            assert_eq!(
                locked.map(|_| ()).map_err(|e| e.code),
                Err(SynkErrorCode::KeyUnavailable)
            );
            assert!(dir.join("identity").exists());
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn signer_answers_map_to_sign_errors() {
        crate::app::runtime::runtime().block_on(async {
            let f = fake();
            let slot = Arc::new(CallbackSlot::new(keys(f.clone(), false)));
            let key = slot.device_key(true).await.expect("key").expect("ready");
            let signer = DartSigner::new(slot, key);
            let msgs = vec![b"one".to_vec(), b"two".to_vec()];
            let sigs = signer
                .sign(SignPurpose::Register, msgs)
                .await
                .expect("signed");
            assert_eq!(sigs.len(), 2);
            for (outcome, err) in [
                (SignOutcome::Cancelled, SignError::Cancelled),
                (SignOutcome::Invalidated, SignError::KeyInvalidated),
            ] {
                *lock(&f.sign_outcome) = outcome;
                let r = signer
                    .sign(SignPurpose::RotateKeys, vec![b"x".to_vec()])
                    .await;
                assert_eq!(r, Err(err));
            }
            // A wrong signature count is refused.
            assert!(
                sign_answer(
                    SignAnswer {
                        outcome: SignOutcome::Signed,
                        signatures: vec![],
                        detail: None
                    },
                    1
                )
                .is_err()
            );
        });
    }

    #[test]
    fn a_replaced_isolate_ends_waiting_calls() {
        crate::app::runtime::runtime().block_on(async {
            let f = fake();
            let slot = Arc::new(CallbackSlot::new(keys(f.clone(), true)));
            let key = slot.device_key(false).await.expect("key").expect("ready");
            let signer = Arc::new(DartSigner::new(slot.clone(), key));
            let s2 = signer.clone();
            let waiting =
                tokio::spawn(
                    async move { s2.sign(SignPurpose::Register, vec![b"m".to_vec()]).await },
                );
            while f.signs.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            // Hot restart: the new isolate attaches its callbacks.
            slot.replace(Some(keys(f.clone(), false)));
            let r = waiting.await.expect("task");
            assert!(matches!(r, Err(SignError::Unavailable(_))), "{r:?}");
            // The new callbacks work.
            assert!(
                signer
                    .sign(SignPurpose::Register, vec![b"m".to_vec()])
                    .await
                    .is_ok()
            );
            // Detached: no isolate at all.
            slot.replace(None);
            assert!(matches!(
                signer
                    .sign(SignPurpose::Register, vec![b"m".to_vec()])
                    .await,
                Err(SignError::Unavailable(_))
            ));
        });
    }

    /// A platform failure is a key-store error with its detail, never "unavailable"
    /// (which the app shows as "no screen lock").
    #[test]
    fn device_key_failures_keep_their_cause() {
        crate::app::runtime::runtime().block_on(async {
            for (state, create, code, text) in [
                (
                    DeviceKeyState::Failed,
                    true,
                    SynkErrorCode::KeyStore,
                    "the device key could not be created: Keychain error -34018",
                ),
                (
                    DeviceKeyState::Failed,
                    false,
                    SynkErrorCode::KeyStore,
                    "the device key could not be read: Keychain error -34018",
                ),
                (
                    DeviceKeyState::Missing,
                    true,
                    SynkErrorCode::KeyStore,
                    "the device key could not be created: Keychain error -34018",
                ),
                (
                    DeviceKeyState::Unavailable,
                    true,
                    SynkErrorCode::KeyUnavailable,
                    "the device key is not available: Keychain error -34018",
                ),
            ] {
                let mut k = keys(fake(), false);
                k.device_key = Box::new(move |_create| {
                    Box::pin(async move {
                        DeviceKeyAnswer {
                            state,
                            public_key: None,
                            detail: Some("Keychain error -34018".into()),
                        }
                    })
                });
                let slot = CallbackSlot::new(k);
                let err = slot.device_key(create).await.expect_err("an error");
                assert_eq!(err.code, code, "{state:?}");
                assert_eq!(err.message, text, "{state:?}");
            }
        });
    }
}
