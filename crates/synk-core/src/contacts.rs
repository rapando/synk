//! Who may connect, and where contacts are (`docs/PROTOCOL.md` §2 "Who may connect",
//! "Addressing").
//!
//! The engine asks these two small traits; it never decides trust itself. The in-memory
//! [`MemoryDirectory`] serves tests and `synk-cli`. The server-backed implementations
//! (contact list with pinned device keys, task 7; presence and brokered addresses,
//! task 8) replace it without engine changes.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use synk_proto::api::PeerAddr;
use synk_proto::identity::{DeviceKey, TransportKey};

/// Contact check for connections (both directions).
pub trait ContactPolicy: Send + Sync + fmt::Debug {
    /// The device key pinned for the connected contact whose current certified transport
    /// key is `transport`, or `None` if it is not a contact (connection closed with code 1).
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey>;
}

/// Where a contact's device can be reached.
pub trait AddressBook: Send + Sync + fmt::Debug {
    /// The last known address of `device`, or `None` when unknown or offline.
    fn lookup(&self, device: &DeviceKey) -> Option<PeerAddr>;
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
