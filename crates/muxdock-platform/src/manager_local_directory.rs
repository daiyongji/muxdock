//! Captured local directory objects, not filesystem isolation or input permits.
//!
//! Only actual existing-directory handles construct this capability. The saved
//! spelling and OS object remain immutable. Rechecking narrows path races but
//! cannot make a later native spawn by string path atomic with this observation.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use muxdock_core::manager_directory::{LocalDirectoryIdentity, LocalDirectoryObject};

#[cfg(windows)]
const MAX_NAME_UNITS: usize = 32_768;

/// An actual held directory plus the path through which this host captured it.
/// There is deliberately no constructor from a saved identity, PID or evidence.
#[derive(Debug)]
pub struct VerifiedLocalDirectory {
    access_path: PathBuf,
    directory: File,
    identity: LocalDirectoryIdentity,
}

impl VerifiedLocalDirectory {
    /// Capture only an absolute existing directory. Errors never create paths or
    /// substitute path spelling for a filesystem object identity.
    pub fn capture(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local directory path must be absolute",
            ));
        }
        let directory = open_directory(path)?;
        let object = object_identity(&directory)?;
        let canonical = canonical_path(&directory, path)?;
        let canonical_at_claim = exact_name(&canonical)?;
        // Especially on Unix, canonicalization is a separate path operation.
        // Check its current referent against the handle we actually captured.
        let named = open_directory(&canonical)?;
        if object_identity(&named)? != object {
            return Err(changed_directory());
        }
        let verified = Self {
            access_path: path.to_path_buf(),
            directory,
            identity: LocalDirectoryIdentity {
                canonical_at_claim,
                object,
            },
        };
        verified.revalidate()?;
        Ok(verified)
    }

    #[must_use]
    pub fn identity(&self) -> &LocalDirectoryIdentity {
        &self.identity
    }

    /// Reopen the original access path and compare the actual object and frozen
    /// canonical name, while retaining the initial handle. Renaming/replacing a
    /// path never silently migrates an old claim. No writes or native I/O occur.
    pub fn revalidate(&self) -> io::Result<()> {
        if object_identity(&self.directory)? != self.identity.object {
            return Err(changed_directory());
        }
        let current = open_directory(&self.access_path)?;
        if object_identity(&current)? != self.identity.object {
            return Err(changed_directory());
        }
        let current_name = exact_name(&canonical_path(&current, &self.access_path)?)?;
        if !same_claimed_directory_name(&self.identity.canonical_at_claim, &current_name)? {
            return Err(changed_directory());
        }
        Ok(())
    }
}

fn exact_name(path: &Path) -> io::Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "local canonical directory name is not representable as UTF-8",
        )
    })
}
fn changed_directory() -> io::Error {
    io::Error::other("local directory object or original canonical name changed")
}
fn check_directory(file: File) -> io::Result<File> {
    if !file.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "local identity requires a directory",
        ));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    check_directory(
        fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)?,
    )
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    check_directory(File::open(path)?)
}

#[cfg(not(any(windows, unix)))]
fn open_directory(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "local directory identity is unsupported on this OS",
    ))
}

#[cfg(windows)]
#[allow(unsafe_code)] // Read FILE_ID_INFO from an owned, already checked directory handle.
pub(crate) fn object_identity(file: &File) -> io::Result<LocalDirectoryObject> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: file owns a live directory handle; info is correctly sized/aligned
    // and remains exclusively borrowed until this synchronous query returns.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&raw mut info).cast(),
            u32::try_from(std::mem::size_of::<FILE_ID_INFO>()).map_err(io::Error::other)?,
        )
    }
    .map_err(io::Error::other)?;
    Ok(LocalDirectoryObject::Windows {
        volume_serial_number: info.VolumeSerialNumber,
        file_id: info.FileId.Identifier,
    })
}

#[cfg(unix)]
pub(crate) fn object_identity(file: &File) -> io::Result<LocalDirectoryObject> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok(LocalDirectoryObject::Unix {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn object_identity(_file: &File) -> io::Result<LocalDirectoryObject> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "local directory identity is unsupported on this OS",
    ))
}

#[cfg(windows)]
#[allow(unsafe_code)] // Query a normalized path using the held directory handle.
pub(crate) fn canonical_path(file: &File, _access: &Path) -> io::Result<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
    let mut units = vec![0_u16; MAX_NAME_UNITS];
    // Normalized names and DOS volume names are both the API defaults (0).
    // SAFETY: file owns the live handle, and the bounded heap buffer is writable.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut units,
            FILE_NAME_NORMALIZED,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    let length = usize::try_from(length).map_err(io::Error::other)?;
    if length >= units.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "canonical directory name exceeds the native path bound",
        ));
    }
    let name = String::from_utf16(&units[..length]).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "local canonical directory name is not representable as UTF-8",
        )
    })?;
    Ok(PathBuf::from(name))
}

#[cfg(not(windows))]
pub(crate) fn canonical_path(_file: &File, access: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(access)
}

/// Conservative name reservation, separate from actual object equality. Windows
/// uses the OS ordinal uppercase table; Unix retains exact canonical spelling.
/// A case-sensitive Windows directory can be conservatively over-reserved.
#[cfg(windows)]
#[allow(unsafe_code)] // The OS compares two bounded, initialized UTF-16 slices.
pub(crate) fn same_claimed_directory_name(left: &str, right: &str) -> io::Result<bool> {
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    validate_claimed_names(left, right)?;
    let left: Vec<_> = left.encode_utf16().take(MAX_NAME_UNITS + 1).collect();
    let right: Vec<_> = right.encode_utf16().take(MAX_NAME_UNITS + 1).collect();
    if left.len() > MAX_NAME_UNITS || right.len() > MAX_NAME_UNITS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "claimed directory name exceeds the native path bound",
        ));
    }
    // SAFETY: lengths fit i32, both buffers are valid, and bool maps to Win32 TRUE.
    let compared = unsafe { CompareStringOrdinal(&left, &right, true) };
    if compared.0 == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(compared == CSTR_EQUAL)
}

#[cfg(not(windows))]
pub(crate) fn same_claimed_directory_name(left: &str, right: &str) -> io::Result<bool> {
    validate_claimed_names(left, right)?;
    Ok(left == right)
}

fn validate_claimed_names(left: &str, right: &str) -> io::Result<()> {
    if left.is_empty() || right.is_empty() || left.contains('\0') || right.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid claimed directory name",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "manager_local_directory_tests.rs"]
pub(crate) mod tests;
