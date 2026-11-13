//! Synk transfer engine: identity, connections, chunking, verification,
//! resume, compression, and route selection.
//!
//! Entry point: [`Engine::start`] with an [`EngineConfig`], then [`Engine::send`] and the
//! [`TransferEvent`] stream. Only [`net`] imports iroh.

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
    AcceptAll, AcceptDecision, AcceptPolicy, Engine, EngineConfig, EngineError, EventReceiver,
    TransferError, Tuning,
};
pub use events::{Direction, FileSummary, PauseReason, Route, TransferEvent, TransferState};
pub use identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};
pub use store::{MemoryStore, TransferStore};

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
