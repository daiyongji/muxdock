//! Host terminal output integration. No input, native evidence or child handle
//! is supplied to this interface. A mounted owner consumes the existing parser.
use muxdock_core::vt::ScreenSize;
use std::io;

pub trait NativeTerminalOutput: Send + Sync {
    /// Feed each new owned-reader chunk exactly once into the transferred parser.
    fn feed_output(&self, bytes: &[u8]);

    /// Serialize a fallible owned-PTY resize and screen update with parser feeds.
    /// A failed PTY resize must leave screen geometry unchanged. The closure is
    /// a resize capability only; it grants no input or process-lifecycle access.
    fn resize(
        &self,
        size: ScreenSize,
        resize_pty: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<bool>;
}

#[cfg(test)]
#[path = "manager_native_terminal_test_support.rs"]
pub(crate) mod test_support;
