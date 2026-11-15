//! Who may connect, and where contacts are (`docs/PROTOCOL.md` §2 "Who may connect",
//! "Addressing").
//!
//! The engine asks these two small traits; it never decides trust itself. The in-memory
//! [`MemoryDirectory`] serves tests and the card mode of `synk-cli`. The server-backed
//! [`crate::link::ServerDirectory`] (contact list with pinned device keys, presence and
//! brokered addresses, task 22) replaces it in production without engine changes.
//!
//! The synchronous methods answer from what the implementation already knows; the
//! asynchronous ones ([`ContactPolicy::check_transport`], [`AddressBook::resolve`]) may
//! ask the server first. Their defaults simply call the synchronous ones.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};

use synk_proto::api::PeerAddr;
use synk_proto::identity::{DeviceCert, DeviceKey, TransportKey};

/// A boxed future returned by the asynchronous look-ups.
pub type LookupFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// May this device be connected to at all (checked before every dial)?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerStatus {
    /// A connected contact.
    Contact,
    /// Not (or no longer) a connected contact: transfers with it end `Failed(NotContact)`.
    NotContact,
    /// The contact's username now presents another device key than the pinned one:
    /// blocked with the key-change warning; transfers end `Failed(BadCertificate)`.
    KeyChanged,
}

/// Contact check for connections (both directions).
pub trait ContactPolicy: Send + Sync + fmt::Debug {
    /// The device key pinned for the connected contact whose current certified transport
    /// key is `transport`, or `None` if it is not a contact (connection closed with code 1).
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey>;

    /// Like [`ContactPolicy::pinned_device`], for the network's connection hooks. May
    /// refresh from the server on a miss (a contact that just rotated its keys).
    fn check_transport<'a>(
        &'a self,
        transport: &'a TransportKey,
    ) -> LookupFuture<'a, Option<DeviceKey>> {
        Box::pin(std::future::ready(self.pinned_device(transport)))
    }

    /// Whether `device` may be dialled. The default allows every device: the dial then
    /// fails or succeeds on the address book and the connection hooks alone.
    fn peer_status(&self, _device: &DeviceKey) -> PeerStatus {
        PeerStatus::Contact
    }

    /// The generation of the newest certificate this policy accepted for `device` (from
    /// the server or an earlier `Hello`), if it keeps certificates. `Hello` refuses a
    /// certificate older than this or than the generation the engine stored itself,
    /// whichever is higher (security review L2).
    fn highest_generation(&self, _device: &DeviceKey) -> Option<u32> {
        None
    }

    /// Whether `transport` is the transport key of the certificate kept with `device`'s
    /// pin (one that verified under the pinned device key), as opposed to a key that only
    /// presence vouches for. A refusal from a dialled endpoint ends the transfers with
    /// `device` only when this holds (security review F-1): an endpoint the server merely
    /// pointed to may be an impostor. The default answers through
    /// [`ContactPolicy::pinned_device`], for policies whose every transport key is a
    /// certified one (the in-memory and card directories).
    fn certifies(&self, device: &DeviceKey, transport: &TransportKey) -> bool {
        self.pinned_device(transport) == Some(*device)
    }

    /// A contact's certificate passed every `Hello` check (PROTOCOL §4.2: valid under the
    /// pinned key, for the connection's transport key, generation not rolled back). A
    /// newer certificate learned this way may be kept.
    fn cert_verified(&self, _cert: &DeviceCert) {}
}

/// Where a contact's device can be reached.
pub trait AddressBook: Send + Sync + fmt::Debug {
    /// The last known address of `device`, or `None` when unknown or offline.
    fn lookup(&self, device: &DeviceKey) -> Option<PeerAddr>;

    /// The address to dial now. May ask the server when nothing is known locally.
    fn resolve<'a>(&'a self, device: &'a DeviceKey) -> LookupFuture<'a, Option<PeerAddr>> {
        Box::pin(std::future::ready(self.lookup(device)))
    }
}

/// In-memory contacts and addresses.
#[derive(Default)]
pub struct MemoryDirectory {
    inner: Mutex<HashMap<DeviceKey, PeerAddr>>,
}

impl fmt::Debug for MemoryDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.inner.lock().map(|m| m.len()).unwrap_or(0);
        write!(f, "MemoryDirectory({n} contacts)")
    }
}

impl MemoryDirectory {
    /// An empty directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces a contact: its pinned device key and its address (whose
    /// `transport_key` is the contact's current certified transport key).
    pub fn insert(&self, device: DeviceKey, addr: PeerAddr) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device, addr);
    }
}

impl ContactPolicy for MemoryDirectory {
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(_, addr)| addr.transport_key == *transport)
            .map(|(device, _)| *device)
    }
}

impl AddressBook for MemoryDirectory {
    fn lookup(&self, device: &DeviceKey) -> Option<PeerAddr> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(device)
            .cloned()
    }
}
