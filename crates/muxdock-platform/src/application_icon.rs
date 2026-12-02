//! Platform application-icon integration.

/// Install PNG artwork as the process application icon.
///
/// macOS does not use an iced/winit window icon for its Dock tile, especially
/// when running a bare development binary outside an `.app` bundle.
#[must_use]
pub fn install_png(png: &[u8]) -> bool {
    imp::install_png(png)
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    pub fn install_png(png: &[u8]) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let data = NSData::with_bytes(png);
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
            return false;
        };
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: `image` is a live NSImage and is never None. AppKit retains
        // the assigned application icon. This function is main-thread gated.
        #[allow(unsafe_code)]
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
        true
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn install_png(_png: &[u8]) -> bool {
        false
    }
}
