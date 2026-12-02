//! Files that project clients upload into `<project>/.muxdock/upload/`.
//!
//! The Host writes each upload to a hidden `.part` file, checks its size and
//! SHA-256, then links it under a name nobody uses yet, so an upload never
//! replaces an existing file. A half-written upload is deleted when its
//! client disconnects, aborts or goes quiet.

use crate::{
    service::{HostService, error},
    store::now_ms,
};
use muxdock_project_proto::{
    api::{ApiError, ApiResult, Command, ErrorCode},
    upload::{UPLOAD_DIR, UPLOAD_MAX_BYTES, UploadDigest, decode_chunk},
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Uploads one connection may have open at once.
const PER_CONNECTION: usize = 4;
/// Uploads the whole Host may have open at once.
const PER_HOST: usize = 16;
/// An upload with no chunk for this long is deleted.
const IDLE_MS: u64 = 120_000;
/// Leftover `.part` files older than this are removed when a new upload
/// starts in the same directory (a Host restart orphans them).
const STALE_PART_MS: u64 = 24 * 60 * 60 * 1000;
const PART_PREFIX: &str = ".upload-";
const PART_SUFFIX: &str = ".part";

pub struct HostUpload {
    connection: String,
    actor: String,
    directory: PathBuf,
    name: String,
    part: PathBuf,
    file: Option<fs::File>,
    size: u64,
    received: u64,
    digest: UploadDigest,
    last_activity_ms: u64,
}

impl Drop for HostUpload {
    fn drop(&mut self) {
        drop(self.file.take());
        // Already gone after a successful finish.
        let _ = fs::remove_file(&self.part);
    }
}

impl HostService {
    pub(crate) fn upload_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::UploadBegin {
                session_id,
                run_id,
                control_generation,
                upload_id,
                name,
                size,
            } => self.begin_upload(
                connection,
                (&session_id, &run_id, control_generation),
                upload_id,
                name,
                size,
            ),
            Command::UploadChunk {
                upload_id,
                offset,
                data,
            } => self.upload_chunk(connection, &upload_id, offset, &data),
            Command::UploadFinish { upload_id, sha256 } => {
                self.finish_upload(connection, &upload_id, &sha256)
            }
            Command::UploadAbort { upload_id } => {
                if self
                    .uploads
                    .get(&upload_id)
                    .is_some_and(|upload| upload.connection == connection)
                {
                    self.uploads.remove(&upload_id);
                }
                Ok(ApiResult::Ok)
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    fn begin_upload(
        &mut self,
        connection: &str,
        (session, run, generation): (&str, &str, u64),
        upload_id: String,
        name: String,
        size: u64,
    ) -> Result<ApiResult, ApiError> {
        // Typing the path into the session needs control anyway; requiring it
        // here also keeps observers from writing into the shared directory.
        self.input_access(connection, session, run, generation)?;
        let (actor, _) = self.actor(connection)?;
        if size > UPLOAD_MAX_BYTES {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Files over 100 MiB cannot be uploaded",
            ));
        }
        if self.uploads.contains_key(&upload_id) {
            return Err(error(ErrorCode::Conflict, "Upload ID is already in use"));
        }
        let open = |connection: Option<&str>| {
            self.uploads
                .values()
                .filter(|upload| connection.is_none_or(|id| upload.connection == id))
                .count()
        };
        if open(Some(connection)) >= PER_CONNECTION || open(None) >= PER_HOST {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Too many uploads at once; wait for the current ones to finish",
            ));
        }
        let project = self
            .store
            .state
            .sessions
            .get(session)
            .and_then(|record| self.store.state.projects.get(&record.dto.project_id))
            .ok_or_else(|| error(ErrorCode::NotFound, "Project not found"))?;
        let directory = Path::new(&project.path).join(UPLOAD_DIR);
        fs::create_dir_all(&directory).map_err(|_| {
            error(
                ErrorCode::Unavailable,
                "Host could not create the project's .muxdock/upload directory",
            )
        })?;
        remove_stale_parts(&directory);
        let part = directory.join(format!("{PART_PREFIX}{upload_id}{PART_SUFFIX}"));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .map_err(|_| error(ErrorCode::Unavailable, "Host could not start the upload"))?;
        self.uploads.insert(
            upload_id,
            HostUpload {
                connection: connection.into(),
                actor,
                directory,
                name,
                part,
                file: Some(file),
                size,
                received: 0,
                digest: UploadDigest::default(),
                last_activity_ms: now_ms(),
            },
        );
        Ok(ApiResult::Ok)
    }

    fn upload_chunk(
        &mut self,
        connection: &str,
        upload_id: &str,
        offset: u64,
        data: &str,
    ) -> Result<ApiResult, ApiError> {
        let upload = self.own_upload(connection, upload_id)?;
        let failure = (|| {
            if offset != upload.received {
                return Err(error(
                    ErrorCode::Conflict,
                    "Upload data arrived out of order",
                ));
            }
            let bytes = decode_chunk(data)
                .ok_or_else(|| error(ErrorCode::InvalidRequest, "Invalid upload data"))?;
            let end = upload
                .received
                .checked_add(bytes.len() as u64)
                .filter(|end| *end <= upload.size)
                .ok_or_else(|| {
                    error(
                        ErrorCode::InvalidRequest,
                        "Upload is larger than its declared size",
                    )
                })?;
            upload
                .file
                .as_mut()
                .ok_or_else(|| error(ErrorCode::Conflict, "Upload already ended"))?
                .write_all(&bytes)
                .map_err(|_| {
                    error(
                        ErrorCode::Unavailable,
                        "Host could not write the upload; its disk may be full",
                    )
                })?;
            upload.digest.update(&bytes);
            upload.received = end;
            upload.last_activity_ms = now_ms();
            Ok(())
        })();
        match failure {
            Ok(()) => Ok(ApiResult::Ok),
            Err(failure) => {
                // Later chunks of a broken upload must not land at a new offset.
                self.uploads.remove(upload_id);
                Err(failure)
            }
        }
    }

    fn finish_upload(
        &mut self,
        connection: &str,
        upload_id: &str,
        sha256: &str,
    ) -> Result<ApiResult, ApiError> {
        self.own_upload(connection, upload_id)?;
        let Some(mut upload) = self.uploads.remove(upload_id) else {
            return Err(gone());
        };
        if upload.received != upload.size {
            return Err(error(ErrorCode::InvalidRequest, "Upload is incomplete"));
        }
        if std::mem::take(&mut upload.digest).finish() != sha256 {
            return Err(error(
                ErrorCode::InvalidRequest,
                "Upload checksum does not match; nothing was saved",
            ));
        }
        let file = upload.file.take();
        if file.is_some_and(|file| file.sync_all().is_err()) {
            return Err(error(
                ErrorCode::Unavailable,
                "Host could not save the upload; its disk may be full",
            ));
        }
        let name = place(&upload.part, &upload.directory, &upload.name).map_err(|_| {
            error(
                ErrorCode::Unavailable,
                "Host could not move the upload into place",
            )
        })?;
        let path = format!("{UPLOAD_DIR}/{name}");
        self.store.audit(&upload.actor, "file_uploaded", &path);
        // The file is saved either way; a failed audit write must not make the
        // client believe the upload failed.
        let _ = self.commit();
        Ok(ApiResult::Uploaded { path })
    }

    fn own_upload(
        &mut self,
        connection: &str,
        upload_id: &str,
    ) -> Result<&mut HostUpload, ApiError> {
        self.uploads
            .get_mut(upload_id)
            .filter(|upload| upload.connection == connection)
            .ok_or_else(gone)
    }

    /// Delete the half-written uploads of a connection that went away.
    pub(crate) fn drop_uploads(&mut self, connection: &str) {
        self.uploads
            .retain(|_, upload| upload.connection != connection);
    }

    /// Delete uploads whose client stopped sending.
    pub(crate) fn expire_uploads(&mut self) {
        let now = now_ms();
        self.uploads
            .retain(|_, upload| now.saturating_sub(upload.last_activity_ms) < IDLE_MS);
    }
}

fn gone() -> ApiError {
    error(
        ErrorCode::NotFound,
        "Upload not found; it may have timed out or been cancelled",
    )
}

/// Give `part` its final name without replacing anything: `name`, then
/// `stem-1.ext`, `stem-2.ext`, … A hard link fails if the name exists, so
/// this cannot overwrite a file created at the same moment.
fn place(part: &Path, directory: &Path, name: &str) -> io::Result<String> {
    for attempt in 0..1000_u32 {
        let candidate = numbered(name, attempt);
        let target = directory.join(&candidate);
        match fs::hard_link(part, &target) {
            Ok(()) => {
                fs::remove_file(part)?;
                return Ok(candidate);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            // File systems without hard links: rename into a free name.
            Err(_) if !target.exists() && target.symlink_metadata().is_err() => {
                fs::rename(part, &target)?;
                return Ok(candidate);
            }
            Err(_) => {}
        }
    }
    Err(io::Error::other("no free upload name"))
}

fn numbered(name: &str, attempt: u32) -> String {
    if attempt == 0 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem}-{attempt}.{ext}"),
        _ => format!("{name}-{attempt}"),
    }
}

fn remove_stale_parts(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(PART_PREFIX) || !name.ends_with(PART_SUFFIX) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age.as_millis() > u128::from(STALE_PART_MS));
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
impl HostService {
    /// Pretend every open upload went quiet `ms` ago.
    pub(crate) fn age_uploads_for_test(&mut self, ms: u64) {
        for upload in self.uploads.values_mut() {
            upload.last_activity_ms = upload.last_activity_ms.saturating_sub(ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_names_keep_the_extension() {
        assert_eq!(numbered("a.png", 0), "a.png");
        assert_eq!(numbered("a.png", 2), "a-2.png");
        assert_eq!(numbered("a.tar.gz", 1), "a.tar-1.gz");
        assert_eq!(numbered("Makefile", 1), "Makefile-1");
        assert_eq!(numbered(".env", 1), ".env-1");
    }
}
