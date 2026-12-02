//! Open URLs / files via the system handler.
//!
//! - Windows: `ShellExecuteW(NULL, "open", url, NULL, NULL, SW_SHOWNORMAL)`
//!   called directly (no shell, so URL metacharacters are not re-parsed).
//! - macOS: spawn `/usr/bin/open` subprocess.
//! - Linux: `xdg-open` (best-effort; muxdock on Linux is dev-only).
//!
//! We expose a trait so a future "preview pane in-app" flow can stub
//! it out; production wiring uses [`SystemOpener`].

/// Opens URLs / files in the system handler.
pub trait OpenExternal: Send + Sync {
    /// Open `url`. Returns `Ok(())` once the system handler has been
    /// asked — does NOT wait for the handler to actually present a UI.
    /// Failures (no handler registered, command not found) surface as
    /// `Err(_)`.
    fn open_url(&self, url: &str) -> std::io::Result<()>;
}

/// Production implementation. Stateless; clone freely.
#[derive(Copy, Clone, Debug, Default)]
pub struct SystemOpener;

impl SystemOpener {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl OpenExternal for SystemOpener {
    fn open_url(&self, url: &str) -> std::io::Result<()> {
        open_url(url)
    }
}

/// Free-function form for callers that don't want to thread an opener
/// through their layers. Equivalent to `SystemOpener.open_url(url)`.
pub fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    #[allow(unsafe_code)] // Single FFI call into ShellExecuteW.
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, PCWSTR, w};

        // HSTRING is NUL-terminated, so its pointer is a valid PCWSTR.
        let file = HSTRING::from(url);
        // SAFETY: the verb (`w!("open")`) and file (`file`) are valid
        // NUL-terminated wide strings that outlive the call; the null
        // parameters/directory and the null hwnd are valid per the API.
        let hinstance = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // Per the Win32 contract, ShellExecuteW succeeds iff the returned
        // (pseudo-)HINSTANCE is greater than 32.
        let code = hinstance.0 as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "ShellExecuteW failed: {code}"
            )))
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        let status = Command::new("/usr/bin/open").arg(url).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "open exited with {status:?}"
            )))
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // Linux dev-only. xdg-open is on every desktop install.
        use std::process::Command;
        let status = Command::new("xdg-open").arg(url).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "xdg-open exited with {status:?}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // We don't actually open anything in unit tests — that would launch
    // a browser on every cargo test run. Just exercise the construction
    // path and the trait-object dispatch.

    #[test]
    fn system_opener_implements_trait() {
        // Type-check only: confirm SystemOpener can be coerced to a
        // trait object. No real open — that would launch a browser.
        fn assert_trait<T: OpenExternal>(_: &T) {}
        assert_trait(&SystemOpener);
    }

    #[test]
    fn system_opener_default_and_const_new_match() {
        let a: SystemOpener = SystemOpener::new();
        let b: SystemOpener = SystemOpener;
        // Both unit-struct values — Debug strings should match.
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }
}
