//! Files dropped or pasted into a shared-project tab go to the Host
//! (ADR-0242). They land in `<project>/.muxdock/upload/`, like an SSH
//! session's, and the tab types `@.muxdock/upload/<name>` once all are saved.

use std::{path::PathBuf, sync::Arc};

use muxdock_project_client::{
    ClientHandle,
    upload::{UploadTarget, send_file},
};
use muxdock_project_proto::{
    api::{ApiError, ErrorCode},
    upload::upload_name_for,
};

use crate::{ingest::IngestItem, ingest_exec::UploadProgress, upload_state::UploadBatchSummary};

#[derive(Debug)]
pub struct PreparedUpload {
    pub files: Vec<UploadFile>,
    pub summary: UploadBatchSummary,
}

#[derive(Debug)]
pub struct UploadFile {
    name: String,
    size: u64,
    source: Source,
}

#[derive(Debug)]
enum Source {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

/// Check the whole batch before anything is sent: plain files only, each
/// within the Host's limit.
/// # Errors
/// A message for the status line naming the file that cannot be sent.
pub fn prepare(items: &[IngestItem], max_bytes: u64) -> Result<PreparedUpload, String> {
    let mut files = Vec::with_capacity(items.len());
    for item in items {
        let file = match item {
            IngestItem::Path(path) => {
                let shown = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                let meta = std::fs::metadata(path)
                    .map_err(|_| format!("找不到或无法读取文件：{shown}"))?;
                if !meta.is_file() {
                    return Err(format!("共享工程暂不支持上传文件夹：{shown}"));
                }
                UploadFile {
                    name: upload_name_for(&shown),
                    size: meta.len(),
                    source: Source::Path(path.clone()),
                }
            }
            IngestItem::Bytes {
                data,
                suggested_name,
            } => UploadFile {
                name: upload_name_for(suggested_name),
                size: data.len() as u64,
                source: Source::Bytes(data.clone()),
            },
        };
        if file.size > max_bytes {
            return Err(format!(
                "{} 有 {}，超过主机允许的 {}，没有上传",
                file.name,
                megabytes(file.size),
                megabytes(max_bytes)
            ));
        }
        files.push(file);
    }
    let first = files.first().ok_or_else(String::new)?;
    let summary = UploadBatchSummary {
        file_label: first.name.clone(),
        file_count: files.len(),
        total_bytes: files
            .iter()
            .try_fold(0_u64, |total, file| total.checked_add(file.size)),
    };
    Ok(PreparedUpload { files, summary })
}

/// Upload every file in order and return their project-relative paths.
/// One failure stops the batch so the tab never types a partial set; files
/// already saved stay on the Host.
/// # Errors
/// A message for the status line.
pub async fn run(
    handle: ClientHandle,
    target: UploadTarget,
    files: Vec<UploadFile>,
    progress: Arc<UploadProgress>,
) -> Result<Vec<String>, String> {
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        let mut reported = 0_u64;
        let mut advance = |acknowledged: u64| {
            progress.advance(acknowledged.saturating_sub(reported));
            reported = acknowledged;
        };
        let sent = match &file.source {
            Source::Path(path) => match tokio::fs::File::open(path).await {
                Ok(mut reader) => {
                    send_file(
                        &handle,
                        &target,
                        &file.name,
                        file.size,
                        &mut reader,
                        &mut advance,
                    )
                    .await
                }
                Err(_) => return Err(failed(&paths, &format!("无法读取 {}", file.name))),
            },
            Source::Bytes(bytes) => {
                send_file(
                    &handle,
                    &target,
                    &file.name,
                    file.size,
                    &mut bytes.as_slice(),
                    &mut advance,
                )
                .await
            }
        };
        match sent {
            Ok(path) => paths.push(path),
            Err(error) => return Err(failed(&paths, &explain(&file.name, &error))),
        }
    }
    Ok(paths)
}

fn explain(name: &str, error: &ApiError) -> String {
    let reason = match error.code {
        ErrorCode::Forbidden => "你已不在控制这个会话".to_owned(),
        ErrorCode::Unavailable if error.message.contains("closed") => "共享工程连接中断".to_owned(),
        _ => error.message.clone(),
    };
    format!("{name} 上传失败：{reason}")
}

/// Mention the files that did reach the Host before the failure.
fn failed(saved: &[String], message: &str) -> String {
    if saved.is_empty() {
        message.to_owned()
    } else {
        format!(
            "{message}（已上传的 {} 个文件留在主机的 .muxdock/upload，路径没有输入）",
            saved.len()
        )
    }
}

#[allow(clippy::cast_precision_loss)]
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn batch_is_checked_before_anything_is_sent() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("my report.pdf");
        std::fs::write(&file, b"12345").unwrap();
        let pasted = IngestItem::Bytes {
            data: vec![1, 2, 3],
            suggested_name: "muxdock-paste-1-0.png".into(),
        };
        let prepared = prepare(&[IngestItem::Path(file.clone()), pasted.clone()], 100).unwrap();
        assert_eq!(prepared.files[0].name, "my_report.pdf");
        assert_eq!(prepared.summary.file_label, "my_report.pdf");
        assert_eq!(prepared.summary.file_count, 2);
        assert_eq!(prepared.summary.total_bytes, Some(8));

        let folder = prepare(&[IngestItem::Path(directory.path().to_path_buf())], 100);
        assert!(folder.unwrap_err().contains("文件夹"));
        let missing = prepare(&[IngestItem::Path(directory.path().join("gone.txt"))], 100);
        assert!(missing.unwrap_err().contains("gone.txt"));
        let too_big = prepare(&[pasted, IngestItem::Path(file)], 4);
        assert!(too_big.unwrap_err().contains("my_report.pdf"));
    }

    #[test]
    fn failures_say_what_was_already_saved() {
        assert_eq!(failed(&[], "x"), "x");
        assert!(failed(&["a".into(), "b".into()], "x").contains("已上传的 2 个文件"));
        let forbidden = ApiError {
            code: ErrorCode::Forbidden,
            message: "This connection is viewing only".into(),
        };
        assert_eq!(
            explain("a.png", &forbidden),
            "a.png 上传失败：你已不在控制这个会话"
        );
    }
}
