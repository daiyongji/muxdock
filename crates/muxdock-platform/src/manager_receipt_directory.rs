//! Held, no-follow receipt directory access. Unlike execution directory claims,
//! Windows handles here exclude DELETE sharing; Unix reads are relative to fds.
//! This is routing integrity, not authentication against same-user file writers.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::manager_local_directory::{canonical_path, object_identity};
use muxdock_core::manager_directory::LocalDirectoryIdentity;

#[derive(Debug)]
pub struct ReceiptDirectory {
    file: File,
    path: PathBuf,
    identity: LocalDirectoryIdentity,
    _ancestors: Vec<File>,
    parent: Option<Arc<Self>>,
}

impl ReceiptDirectory {
    pub(crate) fn capture(path: &Path) -> io::Result<Arc<Self>> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(invalid(
                "receipt directory requires an absolute path without traversal",
            ));
        }
        // Freeze an initial Unix ancestor alias (e.g. a system temp path) to
        // its actual canonical location. The selected root itself must be an
        // ordinary directory. Subsequent checks compare this frozen name/object.
        #[cfg(unix)]
        let canonical = {
            if !fs::symlink_metadata(path)?.file_type().is_dir() {
                return Err(invalid("receipt directory cannot be a symbolic link"));
            }
            fs::canonicalize(path)?
        };
        #[cfg(unix)]
        let path = canonical.as_path();
        let paths: Vec<_> = path.ancestors().collect();
        if paths.len() > 128 {
            return Err(invalid("receipt directory ancestor bound exceeded"));
        }
        let mut held = Vec::new();
        for path in paths.into_iter().rev() {
            held.push(open_directory(held.last(), path)?);
        }
        let file = held
            .pop()
            .ok_or_else(|| invalid("missing receipt directory"))?;
        Self::from_file(file, path, held, None)
    }

    pub(crate) fn ensure(path: &Path) -> io::Result<Arc<Self>> {
        if path.ancestors().count() > 128
            || !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(invalid("invalid receipt root"));
        }
        match fs::symlink_metadata(path) {
            Ok(_) => Self::capture(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let parent_path = path
                    .parent()
                    .ok_or_else(|| invalid("missing receipt parent"))?;
                #[cfg(unix)]
                let parent = match fs::canonicalize(parent_path) {
                    Ok(canonical) => Self::capture(&canonical)?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Self::ensure(parent_path)?
                    }
                    Err(error) => return Err(error),
                };
                #[cfg(not(unix))]
                let parent = Self::ensure(parent_path)?;
                parent.create_child(
                    path.file_name()
                        .ok_or_else(|| invalid("missing receipt name"))?,
                )
            }
            Err(error) => Err(error),
        }
    }

    fn from_file(
        file: File,
        access: &Path,
        ancestors: Vec<File>,
        parent: Option<Arc<Self>>,
    ) -> io::Result<Arc<Self>> {
        check_ordinary(&file, true)?;
        let canonical = canonical_path(&file, access)?;
        let name = canonical
            .to_str()
            .ok_or_else(|| invalid("receipt path is not UTF-8"))?
            .to_owned();
        let identity = LocalDirectoryIdentity {
            canonical_at_claim: name,
            object: object_identity(&file)?,
        };
        Ok(Arc::new(Self {
            file,
            path: canonical,
            identity,
            _ancestors: ancestors,
            parent,
        }))
    }

    pub(crate) fn identity(&self) -> &LocalDirectoryIdentity {
        &self.identity
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn revalidate(&self) -> io::Result<()> {
        if let Some(parent) = &self.parent {
            parent.revalidate()?;
        }
        let current = Self::capture(&self.path)?;
        if current.identity != self.identity || object_identity(&self.file)? != self.identity.object
        {
            return Err(invalid(
                "receipt directory object or canonical path changed",
            ));
        }
        Ok(())
    }

    pub(crate) fn child(self: &Arc<Self>, name: &std::ffi::OsStr) -> io::Result<Arc<Self>> {
        check_name(name)?;
        self.revalidate()?;
        let path = self.path.join(name);
        let file = open_directory(Some(&self.file), &path)?;
        let child = Self::from_file(file, &path, Vec::new(), Some(Arc::clone(self)))?;
        if child.path != path {
            return Err(invalid("redirected receipt child"));
        }
        child.revalidate()?;
        Ok(child)
    }

    pub(crate) fn create_child(self: &Arc<Self>, name: &std::ffi::OsStr) -> io::Result<Arc<Self>> {
        check_name(name)?;
        self.revalidate()?;
        create_directory(&self.file, &self.path.join(name))?;
        self.child(name)
    }

    pub(crate) fn read(&self, name: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
        self.read_with(name, limit, open_file)
    }

    /// Context sources and atomic knowledge snapshots permit normal concurrent
    /// file writers/replacements. This grants no receipt/native observation.
    pub(crate) fn read_shared_source(
        &self,
        name: &str,
        limit: usize,
    ) -> io::Result<Option<Vec<u8>>> {
        self.read_with(name, limit, open_shared_source)
    }

    fn read_with(
        &self,
        name: &str,
        limit: usize,
        open: fn(&File, &Path) -> io::Result<File>,
    ) -> io::Result<Option<Vec<u8>>> {
        check_name(name.as_ref())?;
        self.revalidate()?;
        let file = match open(&self.file, &self.path.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.revalidate()?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        check_ordinary(&file, false)?;
        if file.metadata()?.len() > limit as u64 {
            return Err(invalid("receipt file exceeds bound"));
        }
        let mut bytes = Vec::new();
        file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(invalid("receipt file exceeds bound"));
        }
        self.revalidate()?;
        Ok(Some(bytes))
    }
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn check_name(name: &std::ffi::OsStr) -> io::Result<()> {
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(invalid("receipt child requires one ordinary name"));
    }
    Ok(())
}

fn check_ordinary(file: &File, directory: bool) -> io::Result<()> {
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(invalid("receipt access rejects reparse points"));
        }
    }
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(invalid("receipt entry has the wrong file type"));
    }
    Ok(())
}

#[cfg(windows)]
fn open_directory(_parent: Option<&File>, path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Attribute-only opens do not participate in Windows sharing checks.
    // Directory data access is essential for the omitted DELETE share to hold.
    let file = fs::OpenOptions::new()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES.0 | FILE_LIST_DIRECTORY.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    check_ordinary(&file, true)?;
    Ok(file)
}

#[cfg(windows)]
fn open_file(_parent: &File, path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

#[cfg(windows)]
fn open_shared_source(_parent: &File, path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

#[cfg(not(windows))]
fn open_shared_source(parent: &File, path: &Path) -> io::Result<File> {
    open_file(parent, path)
}

#[cfg(windows)]
fn create_directory(_parent: &File, path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

#[cfg(unix)]
fn open_directory(parent: Option<&File>, path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = if let Some(parent) = parent {
        openat(
            parent,
            path.file_name()
                .ok_or_else(|| invalid("missing directory name"))?,
            flags,
            Mode::empty(),
        )
    } else {
        open(path, flags, Mode::empty())
    }?;
    Ok(File::from(fd))
}

#[cfg(unix)]
fn open_file(parent: &File, path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    // NONBLOCK prevents a replaced FIFO from hanging before the file-type check.
    Ok(File::from(openat(
        parent,
        path.file_name()
            .ok_or_else(|| invalid("missing receipt name"))?,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?))
}

#[cfg(unix)]
fn create_directory(parent: &File, path: &Path) -> io::Result<()> {
    rustix::fs::mkdirat(
        parent,
        path.file_name()
            .ok_or_else(|| invalid("missing receipt name"))?,
        rustix::fs::Mode::from_raw_mode(0o777),
    )?;
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn open_directory(_parent: Option<&File>, _path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "receipt directory access unsupported",
    ))
}
#[cfg(not(any(windows, unix)))]
fn open_file(_parent: &File, _path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "receipt file access unsupported",
    ))
}
#[cfg(not(any(windows, unix)))]
fn create_directory(_parent: &File, _path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "receipt directory creation unsupported",
    ))
}

#[cfg(all(test, unix))]
#[test]
fn manager_receipt_directory_unix_freezes_initial_ancestor_alias_but_rejects_leaf_redirect()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = fs::canonicalize(temp.path())?;
    let original = base.join("original");
    fs::create_dir(&original)?;
    let alias = base.join("alias");
    std::os::unix::fs::symlink(&original, &alias)?;
    let inbox = ReceiptDirectory::ensure(&alias.join("receipts"))?;
    assert_eq!(inbox.path(), original.join("receipts"));
    fs::remove_file(&alias)?;
    fs::create_dir(&alias)?;
    inbox.revalidate()?;
    let path = inbox.path().to_owned();
    fs::rename(&path, original.join("moved"))?;
    std::os::unix::fs::symlink(original.join("moved"), &path)?;
    assert!(inbox.revalidate().is_err());
    assert!(ReceiptDirectory::capture(&path).is_err());
    Ok(())
}
