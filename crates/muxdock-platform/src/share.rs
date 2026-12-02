//! Open the operating system's Share UI for a local file.
//!
//! - Windows: WinRT `DataTransferManager` populated with the file as a
//!   `StorageItem`, surfaced via `IDataTransferManagerInterop::
//!   ShowShareUIForWindow(hwnd)`.
//! - macOS: `NSSharingServicePicker` anchored to the window's content view.
//! - Linux/other: unsupported (muxdock on Linux is dev-only); returns `Err`.
//!
//! MUST be called on the UI (winit main) thread — both OS APIs require it,
//! and the winit thread is already OLE-initialized (STA) for WinRT. The call
//! site uses `iced::window::run`, which runs on that thread.

use std::io;
use std::path::Path;

use raw_window_handle::RawWindowHandle;

/// Invoke the OS share panel for `path`, anchored to the window identified by
/// `handle`. Returns once the share UI has been requested (not when the user
/// finishes choosing). Errors if the handle is the wrong kind, the file can't
/// be wrapped, or the platform has no share UI.
pub fn share_file(handle: RawWindowHandle, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows_impl::share(handle, path)
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::share(handle, path)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (handle, path);
        Err(io::Error::other("share not supported on this platform"))
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io;
    use std::path::Path;

    use raw_window_handle::RawWindowHandle;
    use windows::ApplicationModel::DataTransfer::{
        DataPackage, DataRequestedEventArgs, DataTransferManager,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::{IStorageItem, StorageFile};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::IDataTransferManagerInterop;
    use windows::core::{HSTRING, Interface};
    use windows_collections::IIterable;

    pub fn share(handle: RawWindowHandle, path: &Path) -> io::Result<()> {
        let RawWindowHandle::Win32(h) = handle else {
            return Err(io::Error::other("share: not a Win32 window handle"));
        };
        let hwnd = HWND(h.hwnd.get() as *mut core::ffi::c_void);

        // Pre-resolve the StorageFile so a bad path fails before the UI shows.
        let path_h = HSTRING::from(path);
        let _probe: StorageFile = StorageFile::GetFileFromPathAsync(&path_h)
            .map_err(|e| to_io(&e))?
            .join()
            .map_err(|e| to_io(&e))?;
        let title = HSTRING::from(
            path.file_name()
                .map_or_else(|| path.to_string_lossy(), |s| s.to_string_lossy())
                .as_ref(),
        );
        // The `DataRequested` callback must be `Send + 'static`, and WinRT
        // interface objects (`StorageFile`/`IStorageItem`) are not `Send`. So we
        // capture only the `Send` `HSTRING`s and re-resolve the file inside the
        // handler, which runs synchronously on this (UI/STA) thread when
        // `ShowShareUIForWindow` is invoked below.
        let path_for_handler = path_h;

        // The interop factory bridges a Win32 HWND to the WinRT manager. In
        // In `windows` 0.62 the interop interface lives in `Win32::UI::Shell` as
        // `IDataTransferManagerInterop` (there is no
        // `ApplicationModel::DataTransfer::DataTransferManagerInterop`), and is
        // obtained from the `DataTransferManager` activation factory.
        let interop: IDataTransferManagerInterop =
            windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()
                .map_err(|e| to_io(&e))?;
        // SAFETY: `hwnd` is a live top-level window owned by this process and
        // foreground (the click just focused it); `GetForWindow` only reads the
        // handle and returns a ref-counted WinRT object scoped to this call.
        #[allow(unsafe_code)] // WinRT interop FFI: bridge HWND -> DataTransferManager.
        let manager: DataTransferManager =
            unsafe { interop.GetForWindow(hwnd) }.map_err(|e| to_io(&e))?;

        // The DataRequested handler runs when the flyout asks for content.
        let handler = TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(
            move |_sender, args| {
                if let Some(args) = args.as_ref() {
                    let request = args.Request()?;
                    let data: DataPackage = request.Data()?;
                    data.Properties()?.SetTitle(&title)?;
                    let file: StorageFile =
                        StorageFile::GetFileFromPathAsync(&path_for_handler)?.join()?;
                    let item: IStorageItem = file.cast::<IStorageItem>()?;
                    // windows-collections 0.3 provides a stock WinRT iterable
                    // for interface values; their ABI-safe default form is
                    // `Option<IStorageItem>`.
                    let iterable: IIterable<IStorageItem> = vec![Some(item)].into();
                    data.SetStorageItemsReadOnly(&iterable)?;
                }
                Ok(())
            },
        );
        manager.DataRequested(&handler).map_err(|e| to_io(&e))?;

        // SAFETY: same window contract as `GetForWindow` above — `hwnd` is a
        // live, owned, foreground top-level window; `ShowShareUIForWindow` only
        // reads it to anchor the share flyout.
        #[allow(unsafe_code)] // WinRT interop FFI: open the share UI for the window.
        unsafe { interop.ShowShareUIForWindow(hwnd) }.map_err(|e| to_io(&e))?;
        Ok(())
    }

    fn to_io(e: &windows::core::Error) -> io::Error {
        io::Error::other(format!("windows share: {e}"))
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use std::io;
    use std::path::Path;

    use objc2::AnyThread;
    use objc2_app_kit::{NSSharingServicePicker, NSView};
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSRectEdge, NSSize, NSString, NSURL};
    use raw_window_handle::RawWindowHandle;

    pub fn share(handle: RawWindowHandle, path: &Path) -> io::Result<()> {
        let RawWindowHandle::AppKit(h) = handle else {
            return Err(io::Error::other("share: not an AppKit window handle"));
        };
        // SAFETY: `ns_view` is the content view of a live window owned by this
        // process; we only use it on the main thread (the call site guarantees
        // this) and do not retain it past this call.
        #[allow(unsafe_code)] // AppKit FFI: borrow the window's content view.
        let view: &NSView = unsafe { &*(h.ns_view.as_ptr() as *const NSView) };

        let path_str = NSString::from_str(&path.to_string_lossy());
        // SAFETY: NSURL/NSArray/NSSharingServicePicker are standard AppKit;
        // all calls are on the main thread.
        #[allow(unsafe_code)] // AppKit FFI: build + present the share picker.
        unsafe {
            let url = NSURL::fileURLWithPath(&path_str);
            let items = NSArray::from_slice(&[url.as_ref()]);
            let picker =
                NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &items);
            // Anchor a 1×1 rect at the view's origin; AppKit places the popover.
            let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0));
            picker.showRelativeToRect_ofView_preferredEdge(rect, view, NSRectEdge::MinY);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // We never invoke a real share in tests — that would pop OS UI. Just
    // confirm the function is callable and the signature is stable.
    #[test]
    fn share_file_is_addressable() {
        fn typeck(h: RawWindowHandle, p: &Path) -> io::Result<()> {
            share_file(h, p)
        }
        let _ = typeck as fn(RawWindowHandle, &Path) -> io::Result<()>;
    }
}
