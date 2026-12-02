//! Client side of the muxdock ↔ muxdock-helper protocol.
//!
//! `transport` wraps a child process's stdio with our frame codec.
//! `bootstrap` probes the remote arch and installs the helper.
//! `client` is the typed RPC surface called from muxdock-ui.

pub mod bootstrap;
pub mod client;
pub mod transport;

pub use bootstrap::{Bootstrap, BootstrapError, RemoteArch};
pub use client::{RemoteClient, RemoteError};
