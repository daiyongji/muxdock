use std::fs;
use std::path::Path;

use muxdock_helper_proto::{DirEntryMeta, ErrorCode, ErrorPayload, StatMeta, system_time_to_ms};

/// # Errors
/// Returns an `ErrorPayload` with `NotFound` / `PermissionDenied` / `Io`
/// depending on the underlying error.
pub fn stat(path: &str) -> Result<StatMeta, ErrorPayload> {
    let p = Path::new(path);
    let meta = fs::metadata(p).map_err(|e| map_io(&e))?;
    Ok(StatMeta {
        path: path.to_string(),
        is_dir: meta.is_dir(),
        size: meta.len(),
        mode: mode_bits(&meta),
        modified_ms: meta.modified().ok().map_or(0, system_time_to_ms),
    })
}

/// # Errors
/// Returns an `ErrorPayload` on IO failure.
pub fn list_dir(path: &str, hidden: bool) -> Result<Vec<DirEntryMeta>, ErrorPayload> {
    let mut out = Vec::new();
    let entries = fs::read_dir(path).map_err(|e| map_io(&e))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let meta = entry.metadata().map_err(|e| map_io(&e))?;
        out.push(DirEntryMeta {
            name,
            is_dir: meta.is_dir(),
            size: meta.len(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn map_io(e: &std::io::Error) -> ErrorPayload {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => ErrorCode::NotFound,
        std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        _ => ErrorCode::Io,
    };
    ErrorPayload {
        code,
        message: e.to_string(),
    }
}

#[cfg(unix)]
fn mode_bits(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode()
}

#[cfg(not(unix))]
fn mode_bits(meta: &fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn stat_returns_not_found_for_missing_path() {
        let r = stat("/path/that/does/not/exist/at/all");
        match r {
            Err(p) => assert_eq!(p.code, ErrorCode::NotFound),
            Ok(_) => panic!("expected NotFound"),
        }
    }

    #[test]
    fn list_dir_filters_hidden_by_default() {
        let tmp = std::env::temp_dir().join("muxdock_helper_test_listdir");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("a.txt"), b"x").unwrap();
        fs::write(tmp.join(".secret"), b"y").unwrap();

        let visible = list_dir(tmp.to_str().unwrap(), false).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "a.txt");

        let all = list_dir(tmp.to_str().unwrap(), true).unwrap();
        assert_eq!(all.len(), 2);

        let _ = fs::remove_dir_all(&tmp);
    }
}
