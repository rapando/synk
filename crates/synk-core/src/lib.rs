//! Synk transfer engine: identity, connections, chunking, verification,
//! resume, compression, and route selection.
//!
//! Entry point: [`Engine::start`] with an [`EngineConfig`], then [`Engine::send`] and the
//! [`TransferEvent`] stream. Only [`net`] imports iroh.
//!
//! With a [`FileStore`] as the configured store, every transfer survives a lost
//! connection, a process kill, and a reboot on either side: [`Engine::start`] loads the
//! stored transfers and continues them from the last verified leaf.
//!
//! With a Synk server: [`KeyStore`] holds this device's identity, [`ServerLink`]
//! registers, logs in, keeps contacts, presence, and events current, and provides the
//! engine's contact policy, address book, and relay (see [`link`]).

pub mod albums;
pub mod contacts;
pub mod device;
pub mod engine;
pub mod events;
mod files;
pub mod guest;
pub mod history;
pub mod identity;
pub mod keystore;
pub mod link;
pub mod names;
pub mod net;
pub mod report;
pub mod store;
pub mod tree;
mod wire;

pub use contacts::{AddressBook, ContactPolicy, MemoryDirectory, PeerStatus};
pub use device::{DeviceDescriptor, device_fingerprint};
pub use engine::{
    AcceptAll, AcceptDecision, AcceptPolicy, Checkpointing, Engine, EngineConfig, EngineControl,
    EngineError, EventReceiver, FileNameError, Retry, TransferError, TransferObserver, Tuning,
    TuningError,
};
pub use events::{Direction, FileSummary, PauseReason, Route, TransferEvent, TransferState};
pub use history::{HistoryRecord, HistoryStore};
pub use identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SignError, SignFuture, SignPurpose,
    SoftwareDeviceSigner, TransportSecret,
};
pub use keystore::{
    FileSecretStore, KeyStore, KeyStoreError, MemorySecretStore, PendingRecovery, SecretStore,
};
pub use link::{LinkConfig, LinkError, LinkEvent, LinkState, RecoveryOutcome, ServerLink};
pub use net::{Congestion, NetStatus, RelayState, TransportTuning};
pub use store::{FileStore, MemoryStore, StoredTransfer, TransferStore};

/// Human-readable engine name and version, e.g. `"Synk engine 0.1.0"`.
pub fn engine_version() -> String {
    format!("Synk engine {}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_version_includes_crate_version() {
        assert_eq!(
            engine_version(),
            format!("Synk engine {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
