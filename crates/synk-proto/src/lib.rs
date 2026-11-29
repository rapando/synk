//! Synk wire types and protocol version.
//!
//! Every type that crosses the network lives here and only here. The engine,
//! server, FFI layer, and Dart code use these definitions rather than
//! redefining them. The design is in `docs/PROTOCOL.md`; section numbers in the
//! module docs refer to it.
//!
//! - [`peer`]: device-to-device messages over iroh/QUIC (CBOR, [`codec`]).
//! - [`api`]: client ↔ server HTTPS API (JSON).
//! - [`identity`]: keys, the device certificate, and signed byte layouts.
//! - [`chunking`]: leaf and hold-segment arithmetic.
//! - [`hold`]: held-file envelope and encryption byte layouts.
//!
//! - [`verify`] (feature `verify`): signature checks for the [`identity`] layouts.
//!
//! This crate does no networking or I/O, and no crypto except signature verification
//! behind the `verify` feature.

pub mod api;
pub mod bytes;
pub mod chunking;
pub mod codec;
pub mod guest;
pub mod hold;
pub mod identity;
pub mod ids;
pub mod peer;
pub mod username;
#[cfg(feature = "verify")]
pub mod verify;

pub use bytes::{ByteBuf, FromBase64, Hash};
pub use peer::ALPN;

/// Protocol version spoken by this build (peer `Hello` and the server API header).
/// Additive changes (new optional fields) do not bump it; new message types or
/// changed semantics do.
pub const PROTOCOL_VERSION: u16 = 1;

/// Oldest protocol version this build still speaks.
pub const MIN_PROTOCOL_VERSION: u16 = 1;

/// Picks the version two peers use: the highest both speak, or `None`.
pub fn negotiate_version(peer_max: u16, peer_min: u16) -> Option<u16> {
    let v = PROTOCOL_VERSION.min(peer_max);
    (v >= MIN_PROTOCOL_VERSION && v >= peer_min).then_some(v)
}

#[cfg(test)]
mod tests;
