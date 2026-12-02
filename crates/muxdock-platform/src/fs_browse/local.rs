//! Local filesystem `DirSource` — wraps `std::fs::read_dir`.

use std::io::ErrorKind;

use super::{BrowseError, DirEntry, DirSource};

#[derive(Default)]
pub struct LocalDirSource;

impl LocalDirSource {
    /// Resolve a user-entered local path and list its child directories.
    ///
    /// `std::path::absolute` delegates separator handling to the host, so a
    /// Windows path pasted as `D:/folder/subfolder` is accepted and reflected
    /// back in native spelling instead of being rejected by the shell dialog.
    pub fn list_expanded(&mut self, path: &str) -> Result<(String, Vec<DirEntry>), BrowseError> {
        let path = path.trim();
        if path.is_empty() {
            return Err(BrowseError::NotFound);
        }
        // A drive prefix in a folder picker means its root. Windows otherwise
        // expands `D:` to the process's current directory on that drive.
        #[cfg(windows)]
        let drive_root = (path.len() == 2
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':')
            .then(|| format!("{path}\\"));
        #[cfg(windows)]
        let path = drive_root.as_deref().unwrap_or(path);
        let resolved = std::path::absolute(path).map_err(|error| map_io(&error))?;
        if !resolved.is_dir() {
            return Err(BrowseError::NotFound);
        }
        let display = resolved.to_string_lossy().into_owned();
        self.list(&display).map(|entries| (display, entries))
    }

    /// List an exact local directory, or filter its existing parent when the
    /// final path component is still being typed.
    ///
    /// The local picker validates on every edit. Treating `D:\\work\\ixt` as
    /// only an exact path turns normal type-to-filter input into `NotFound`.
    /// A missing final component therefore falls back to listing `D:\\work`
    /// and returns `ixt` as a case-insensitive filter. Inputs ending in a path
    /// separator remain exact-directory requests, so a genuinely missing
    /// `D:\\work\\missing\\` still reports an error.
    pub fn list_expanded_or_parent(
        &mut self,
        path: &str,
    ) -> Result<(String, Option<String>, Vec<DirEntry>), BrowseError> {
        match self.list_expanded(path) {
            Ok((resolved, entries)) => Ok((resolved, None, entries)),
            Err(BrowseError::NotFound) => {
                let path = path.trim();
                if path.ends_with('\\') || path.ends_with('/') {
                    return Err(BrowseError::NotFound);
                }

                let candidate = std::path::Path::new(path);
                let filter = candidate
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .filter(|name| !name.is_empty())
                    .ok_or(BrowseError::NotFound)?
                    .to_string();
                let parent = candidate.parent().ok_or(BrowseError::NotFound)?;
                let parent = if parent.as_os_str().is_empty() {
                    std::path::Path::new(".")
                } else {
                    parent
                };
                let (resolved, entries) = self.list_expanded(&parent.to_string_lossy())?;
                Ok((resolved, Some(filter), entries))
            }
            Err(error) => Err(error),
        }
    }
}

impl DirSource for LocalDirSource {
    fn list(&mut self, path: &str) -> Result<Vec<DirEntry>, BrowseError> {
        let read = match std::fs::read_dir(path) {
            Ok(r) => r,
            Err(e) => return Err(map_io(&e)),
        };
        let mut out = Vec::new();
        for entry in read.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                out.push(DirEntry {
                    name: name.to_string(),
                });
            }
        }
        out.sort_by_key(|e| e.name.to_lowercase());
        Ok(out)
    }
}

fn map_io(e: &std::io::Error) -> BrowseError {
    match e.kind() {
        ErrorKind::NotFound => BrowseError::NotFound,
        ErrorKind::PermissionDenied => BrowseError::PermissionDenied,
        _ => BrowseError::Io(e.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn lists_only_directories_sorted_case_insensitive() {
        let tmp = tempfile_dir();
        fs::create_dir(tmp.join("Bravo")).unwrap();
        fs::create_dir(tmp.join("alpha")).unwrap();
        fs::write(tmp.join("file.txt"), b"x").unwrap();

        let mut src = LocalDirSource;
        let entries = src.list(tmp.to_str().unwrap()).unwrap();
        let names: Vec<_> = entries.into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["alpha", "Bravo"]);
    }

    #[test]
    fn missing_path_returns_not_found() {
        let mut src = LocalDirSource;
        let err = src.list("/definitely/nonexistent/xyz").unwrap_err();
        assert_eq!(err, BrowseError::NotFound);
    }

    #[test]
    fn list_expanded_returns_an_absolute_directory() {
        let tmp = tempfile_dir();
        fs::create_dir(tmp.join("child")).unwrap();
        let mut src = LocalDirSource;
        let (resolved, entries) = src.list_expanded(tmp.to_str().unwrap()).unwrap();
        assert!(std::path::Path::new(&resolved).is_absolute());
        assert_eq!(
            entries,
            vec![DirEntry {
                name: "child".into()
            }]
        );
    }

    #[test]
    fn missing_final_component_lists_parent_for_type_to_filter() {
        let tmp = tempfile_dir();
        fs::create_dir(tmp.join("ixtop等11个文件")).unwrap();
        fs::create_dir(tmp.join("misc_scripts")).unwrap();
        let input = tmp.join("ixtop");

        let mut src = LocalDirSource;
        let (resolved, filter, entries) = src
            .list_expanded_or_parent(input.to_str().unwrap())
            .unwrap();

        assert_eq!(std::path::Path::new(&resolved), tmp);
        assert_eq!(filter.as_deref(), Some("ixtop"));
        assert!(entries.iter().any(|entry| entry.name == "ixtop等11个文件"));
    }

    #[test]
    fn exact_directory_does_not_become_a_parent_filter() {
        let tmp = tempfile_dir();
        let exact = tmp.join("existing");
        fs::create_dir(&exact).unwrap();
        fs::create_dir(exact.join("child")).unwrap();

        let mut src = LocalDirSource;
        let (resolved, filter, entries) = src
            .list_expanded_or_parent(exact.to_str().unwrap())
            .unwrap();

        assert_eq!(std::path::Path::new(&resolved), exact);
        assert_eq!(filter, None);
        assert_eq!(
            entries,
            vec![DirEntry {
                name: "child".into()
            }]
        );
    }

    #[cfg(windows)]
    #[test]
    fn bare_drive_lists_the_root_instead_of_the_process_directory() {
        let cwd = std::env::current_dir().unwrap();
        let cwd_text = cwd.to_str().unwrap();
        let drive = &cwd_text[..2];
        let mut src = LocalDirSource;
        let (resolved, filter, _) = src.list_expanded_or_parent(drive).unwrap();
        assert_eq!(
            std::path::Path::new(&resolved),
            std::path::PathBuf::from(format!("{drive}\\"))
        );
        assert_eq!(filter, None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_forward_slash_path_is_accepted() {
        let tmp = tempfile_dir();
        let pasted = tmp.to_string_lossy().replace('\\', "/");
        let mut src = LocalDirSource;
        let (resolved, _) = src.list_expanded(&pasted).unwrap();
        assert!(std::path::Path::new(&resolved).is_absolute());
        assert!(resolved.contains('\\'));
    }

    /// Manual tempdir creation — no `tempfile` dep on this crate.
    fn tempfile_dir() -> std::path::PathBuf {
        use std::time::SystemTime;
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("muxdock_fs_browse_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
