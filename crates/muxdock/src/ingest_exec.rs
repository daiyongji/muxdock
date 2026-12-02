//! Impure executor for ingest `RefPlan`s. Runs inside `spawn_blocking`:
//! writes staged bytes, performs SSH uploads, and produces the final
//! `@<ref>` inject text. Pure planning lives in `crate::ingest`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ingest::{LocalSource, RefAction, RefPlan};
use muxdock_platform::path_translate::windows_to_wsl_mount;

/// How to reach the focused SSH host (mirrors `DockTarget::Ssh` fields).
#[derive(Clone, Debug)]
pub struct SshDest {
    pub host_arg: String,
    pub port: Option<u16>,
}

/// Thread-safe progress shared by the blocking SSH executor and the UI.
/// Bytes advance only after the remote helper acknowledges a chunk.
#[derive(Debug, Default)]
pub struct UploadProgress {
    accepted_bytes: AtomicU64,
}

impl UploadProgress {
    pub(crate) fn advance(&self, bytes: u64) {
        self.accepted_bytes.fetch_add(bytes, Ordering::Relaxed);
        // This counter is updated by a blocking worker. Wake iced after each
        // acknowledged helper chunk so the pane card reads the new value.
        crate::redraw_signal::notify_render_now();
    }

    #[must_use]
    pub fn accepted_bytes(&self) -> u64 {
        self.accepted_bytes.load(Ordering::Relaxed)
    }
}

/// Inputs the executor needs that aren't in the plan.
pub struct ExecCtx {
    /// Focused local session cwd (project root) — relative staging anchors here.
    pub local_cwd: PathBuf,
    /// Set when the focused session is SSH.
    pub ssh: Option<SshDest>,
    /// Present for visible SSH uploads; omitted for local/WSL staging.
    pub progress: Option<Arc<UploadProgress>>,
}

/// Run all plans, returning the resolved reference strings (in order) or an
/// error message suitable for the status flash. A single failure aborts the
/// batch (so we never inject a half-uploaded set).
///
/// # Errors
/// Returns a human-readable message on the first staging/upload failure.
pub fn execute(plans: &[RefPlan], ctx: &ExecCtx) -> Result<Vec<String>, String> {
    let mut refs = Vec::with_capacity(plans.len());
    for plan in plans {
        let reference = run_one(plan, ctx)?;
        refs.push(reference);
    }
    Ok(refs)
}

fn run_one(plan: &RefPlan, ctx: &ExecCtx) -> Result<String, String> {
    match &plan.action {
        RefAction::None => Ok(plan.reference.clone()),

        RefAction::StageLocal { dest, data } => {
            // `dest` is relative (`.muxdock/upload/<name>`); anchor on cwd.
            let abs = ctx.local_cwd.join(dest);
            write_with_parents(&abs, data)?;
            Ok(plan.reference.clone())
        }

        RefAction::UploadSsh { local, remote_path } => {
            let ssh = ctx
                .ssh
                .as_ref()
                .ok_or_else(|| "internal: SSH plan without SSH context".to_string())?;
            let local_path = materialize_local(local)?;
            upload(ssh, &local_path, remote_path, ctx.progress.as_deref())?;
            Ok(plan.reference.clone())
        }

        RefAction::StageWslTemp { name, data } => {
            let tmp = std::env::temp_dir().join("muxdock-upload");
            let abs = tmp.join(name);
            write_with_parents(&abs, data)?;
            // The real reference is the /mnt path of the temp file.
            windows_to_wsl_mount(&abs)
                .ok_or_else(|| format!("cannot translate temp path {}", abs.display()))
        }
    }
}

/// Ensure a `LocalSource` is on disk; return its absolute path.
fn materialize_local(src: &LocalSource) -> Result<PathBuf, String> {
    match src {
        LocalSource::Existing(p) => Ok(p.clone()),
        LocalSource::Bytes { name, data } => {
            let tmp = std::env::temp_dir().join("muxdock-upload");
            let abs = tmp.join(name);
            write_with_parents(&abs, data)?;
            Ok(abs)
        }
    }
}

fn write_with_parents(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    fs::write(path, data).map_err(|e| format!("write {}: {e}", path.display()))
}

fn upload(
    ssh: &SshDest,
    local: &Path,
    remote_path: &str,
    progress: Option<&UploadProgress>,
) -> Result<(), String> {
    let mut client = crate::config::spawn_helper_pub(&ssh.host_arg, ssh.port)
        .map_err(|e| format!("connect: {e}"))?;
    client
        .handshake(crate::config::helper_version())
        .map_err(|e| format!("handshake: {e}"))?;
    let res = client
        .upload_with_progress(local, remote_path, |bytes| {
            if let Some(progress) = progress {
                progress.advance(bytes);
            }
        })
        .map_err(|e| format!("upload: {e}"));
    let _ = client.shutdown();
    res
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::ingest::RefPlan;

    #[test]
    fn stage_local_writes_relative_to_cwd() {
        let dir = std::env::temp_dir().join("muxdock_ingest_exec_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let plan = RefPlan {
            action: RefAction::StageLocal {
                dest: PathBuf::from(".muxdock/upload").join("a.png"),
                data: vec![9, 9, 9],
            },
            reference: ".muxdock/upload/a.png".into(),
        };
        let ctx = ExecCtx {
            local_cwd: dir.clone(),
            ssh: None,
            progress: None,
        };
        let refs = execute(&[plan], &ctx).unwrap();
        assert_eq!(refs, vec![".muxdock/upload/a.png".to_string()]);
        let written = fs::read(dir.join(".muxdock/upload/a.png")).unwrap();
        assert_eq!(written, vec![9, 9, 9]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn none_action_passes_reference_through() {
        let plan = RefPlan {
            action: RefAction::None,
            reference: r"C:\x\a".into(),
        };
        let ctx = ExecCtx {
            local_cwd: PathBuf::from("."),
            ssh: None,
            progress: None,
        };
        assert_eq!(execute(&[plan], &ctx).unwrap(), vec![r"C:\x\a".to_string()]);
    }
}
