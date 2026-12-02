use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use muxdock_helper_proto::{ErrorCode, ErrorPayload};

/// Server-side state for ongoing transfers. Single-threaded: the helper
/// processes one request at a time off stdio.
#[derive(Default)]
pub struct TransferTable {
    next_id: u32,
    uploads: HashMap<u32, UploadSlot>,
    downloads: HashMap<u32, DownloadSlot>,
}

struct UploadSlot {
    tmp_path: PathBuf,
    final_path: PathBuf,
    file: File,
    hasher: Sha256,
    expected_size: u64,
    written: u64,
}

struct DownloadSlot {
    file: File,
    #[allow(dead_code)] // captured at download_start so callers can read it from the response
    size: u64,
}

impl TransferTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// # Errors
    /// Returns an `ErrorPayload` if the file cannot be opened for writing.
    pub fn upload_start(&mut self, path: &str, size: u64, _mode: u32) -> Result<u32, ErrorPayload> {
        let final_path = PathBuf::from(path);
        let tmp_path = tmp_sibling(&final_path);
        if let Some(parent) = final_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| io_err(&e))?;
        }
        let file = File::create(&tmp_path).map_err(|e| io_err(&e))?;
        let id = self.allocate_id();
        self.uploads.insert(
            id,
            UploadSlot {
                tmp_path,
                final_path,
                file,
                hasher: Sha256::new(),
                expected_size: size,
                written: 0,
            },
        );
        Ok(id)
    }

    /// # Errors
    /// Returns an `ErrorPayload` if the stream id is unknown or write fails.
    pub fn upload_chunk(&mut self, stream_id: u32, data: &[u8]) -> Result<(), ErrorPayload> {
        let slot = self
            .uploads
            .get_mut(&stream_id)
            .ok_or_else(|| bad_req("unknown upload stream"))?;
        slot.file.write_all(data).map_err(|e| io_err(&e))?;
        slot.hasher.update(data);
        slot.written = slot.written.saturating_add(data.len() as u64);
        Ok(())
    }

    /// # Errors
    /// Returns an `ErrorPayload` if hash mismatches, size mismatches, or
    /// the rename fails.
    pub fn upload_finish(
        &mut self,
        stream_id: u32,
        expected_sha256: &str,
    ) -> Result<(), ErrorPayload> {
        let slot = self
            .uploads
            .remove(&stream_id)
            .ok_or_else(|| bad_req("unknown upload stream"))?;
        let UploadSlot {
            tmp_path,
            final_path,
            file,
            hasher,
            expected_size,
            written,
        } = slot;
        drop(file);
        if written != expected_size {
            let _ = fs::remove_file(&tmp_path);
            return Err(bad_req(&format!(
                "size mismatch: declared {expected_size}, received {written}"
            )));
        }
        let got = hex(&hasher.finalize());
        if !got.eq_ignore_ascii_case(expected_sha256) {
            let _ = fs::remove_file(&tmp_path);
            return Err(bad_req(&format!(
                "sha256 mismatch: expected {expected_sha256}, got {got}"
            )));
        }
        fs::rename(&tmp_path, &final_path).map_err(|e| io_err(&e))?;
        Ok(())
    }

    /// # Errors
    /// Returns an `ErrorPayload` if the file cannot be opened.
    pub fn download_start(&mut self, path: &str) -> Result<(u32, u64), ErrorPayload> {
        let file = File::open(path).map_err(|e| io_err(&e))?;
        let size = file.metadata().map_err(|e| io_err(&e))?.len();
        let id = self.allocate_id();
        self.downloads.insert(id, DownloadSlot { file, size });
        Ok((id, size))
    }

    /// Read up to `max_bytes`. Returns `(bytes, eof)`. When `eof` is true
    /// the slot is removed.
    ///
    /// # Errors
    /// Returns an `ErrorPayload` if the stream id is unknown or read fails.
    pub fn download_next(
        &mut self,
        stream_id: u32,
        max_bytes: u32,
    ) -> Result<(Vec<u8>, bool), ErrorPayload> {
        let max = max_bytes.min(1 << 20) as usize;
        let slot = self
            .downloads
            .get_mut(&stream_id)
            .ok_or_else(|| bad_req("unknown download stream"))?;
        let mut buf = vec![0u8; max];
        let mut total = 0;
        let mut eof = false;
        while total < buf.len() {
            match slot.file.read(&mut buf[total..]) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(io_err(&e)),
            }
        }
        buf.truncate(total);
        if eof {
            self.downloads.remove(&stream_id);
        }
        Ok((buf, eof))
    }

    fn allocate_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }
}

fn tmp_sibling(p: &std::path::Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".muxdock.tmp");
    PathBuf::from(s)
}

fn io_err(e: &std::io::Error) -> ErrorPayload {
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

fn bad_req(msg: &str) -> ErrorPayload {
    ErrorPayload {
        code: ErrorCode::BadRequest,
        message: msg.to_string(),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn sha256_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex(&h.finalize())
    }

    #[test]
    fn upload_round_trip_writes_file_atomically() {
        let tmp = std::env::temp_dir().join("muxdock_helper_upload_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let target = tmp.join("out.bin");

        let mut table = TransferTable::new();
        let payload = b"hello, muxdock!".to_vec();
        let id = table
            .upload_start(target.to_str().unwrap(), payload.len() as u64, 0o644)
            .unwrap();
        table.upload_chunk(id, &payload).unwrap();
        table.upload_finish(id, &sha256_hex(&payload)).unwrap();

        let written = fs::read(&target).unwrap();
        assert_eq!(written, payload);
        let mut entries = fs::read_dir(&tmp).unwrap();
        assert!(entries.all(|e| {
            !e.unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".muxdock.tmp")
        }));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upload_hash_mismatch_rejects_and_cleans_up_tmp() {
        let tmp = std::env::temp_dir().join("muxdock_helper_upload_hash_mismatch");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let target = tmp.join("out.bin");

        let mut table = TransferTable::new();
        let payload = b"abc".to_vec();
        let id = table
            .upload_start(target.to_str().unwrap(), payload.len() as u64, 0o644)
            .unwrap();
        table.upload_chunk(id, &payload).unwrap();
        let result = table.upload_finish(
            id,
            "0000000000000000000000000000000000000000000000000000000000000000",
        );
        assert!(matches!(result, Err(p) if p.code == ErrorCode::BadRequest));
        assert!(!target.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn download_streams_chunks_until_eof() {
        let tmp = std::env::temp_dir().join("muxdock_helper_download_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("src.bin");
        let payload: Vec<u8> = (0..1000u32).flat_map(u32::to_be_bytes).collect();
        fs::write(&src, &payload).unwrap();

        let mut table = TransferTable::new();
        let (id, size) = table.download_start(src.to_str().unwrap()).unwrap();
        assert_eq!(usize::try_from(size).unwrap(), payload.len());

        let mut got = Vec::new();
        loop {
            let (chunk, eof) = table.download_next(id, 200).unwrap();
            got.extend_from_slice(&chunk);
            if eof {
                break;
            }
        }
        assert_eq!(got, payload);

        let _ = fs::remove_dir_all(&tmp);
    }
}
