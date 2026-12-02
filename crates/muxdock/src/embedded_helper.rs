//! Access to the helper binaries embedded by `build.rs`.

#![allow(dead_code)] // wired into RemoteClient bootstrap in Task 5.2

use muxdock_helper_proto::PROTOCOL_VERSION;
use muxdock_platform::remote::bootstrap::RemoteArch;

pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// On-disk install identity for the remote helper: the package version
/// plus the wire `PROTOCOL_VERSION` (e.g. `0.0.0-p2`). Encoding the
/// protocol version in the install path means a protocol bump always
/// maps to a fresh path, so an incompatible remote helper is reinstalled
/// instead of being reused and failing the handshake.
#[must_use]
pub fn helper_install_tag() -> String {
    format!("{HELPER_VERSION}-p{PROTOCOL_VERSION}")
}

/// Return the gzipped helper bytes for the given remote arch. Empty
/// slice means this build doesn't have a packaged helper for that arch
/// (developer build with no `cargo xtask package-helpers` run).
#[must_use]
pub fn helper_bytes_for(arch: RemoteArch) -> &'static [u8] {
    match arch {
        RemoteArch::LinuxX86_64 => include_bytes!(concat!(
            env!("MUXDOCK_HELPERS_OUT_DIR"),
            "/muxdock-helper-x86_64-unknown-linux-musl.gz"
        )),
        RemoteArch::LinuxAarch64 => include_bytes!(concat!(
            env!("MUXDOCK_HELPERS_OUT_DIR"),
            "/muxdock-helper-aarch64-unknown-linux-musl.gz"
        )),
        RemoteArch::DarwinX86_64 => include_bytes!(concat!(
            env!("MUXDOCK_HELPERS_OUT_DIR"),
            "/muxdock-helper-x86_64-apple-darwin.gz"
        )),
        RemoteArch::DarwinAarch64 => include_bytes!(concat!(
            env!("MUXDOCK_HELPERS_OUT_DIR"),
            "/muxdock-helper-aarch64-apple-darwin.gz"
        )),
    }
}

#[must_use]
pub const fn is_packaged(bytes: &[u8]) -> bool {
    !bytes.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_tag_encodes_protocol_version() {
        let tag = helper_install_tag();
        // The tag must change when the wire protocol changes, so a stale
        // remote helper is reinstalled rather than reused (see ADR-0012).
        assert!(tag.ends_with(&format!("-p{PROTOCOL_VERSION}")));
        assert!(tag.starts_with(HELPER_VERSION));
    }
}
