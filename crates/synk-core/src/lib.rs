//! Synk transfer engine: identity, connections, chunking, verification,
//! resume, compression, and route selection.
//!
//! Entry point: [`Engine::start`] with an [`EngineConfig`], then [`Engine::send`] and the
//! [`TransferEvent`] stream. Only [`net`] imports iroh.
//!
//! With a [`FileStore`] as the configured store, every transfer survives a lost
//! connection, a process kill, and a reboot on either side: [`Engine::start`] loads the
//! stored transfers and continues them from the last verified leaf.

pub mod contacts;
pub mod engine;
pub mod events;
mod files;
pub mod identity;
pub mod names;
pub mod net;
pub mod store;
pub mod tree;
mod wire;

pub use contacts::{AddressBook, ContactPolicy, MemoryDirectory};
pub use engine::{
    AcceptAll, AcceptDecision, AcceptPolicy, Checkpointing, Engine, EngineConfig, EngineError,
    EventReceiver, Retry, TransferError, TransferObserver, Tuning,
};
pub use events::{Direction, FileSummary, PauseReason, Route, TransferEvent, TransferState};
pub use identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};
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
