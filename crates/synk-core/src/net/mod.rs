//! Networking layer of the engine.
//!
//! This module is the only place in the whole codebase allowed to import
//! `iroh` (or any iroh-* crate). Everything else talks to the network through
//! the types this module exposes, so iroh can be upgraded or replaced here
//! without touching the rest of the engine, the FFI surface, or the server.

pub mod spike;
