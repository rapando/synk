//! Synk wire types and protocol version.
//!
//! Every type that crosses the network lives here and only here. The engine,
//! server, FFI layer, and Dart code use these definitions rather than
//! redefining them. Types are added by the protocol task (see `docs/PROTOCOL.md`).
