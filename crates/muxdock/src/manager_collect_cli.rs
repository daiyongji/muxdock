//! Explicit one-poll original-Run recovery. No native runtime or MCP mutation port.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use muxdock_core::manager::{RunId, RunRef};
use muxdock_core::manager_workspace::ManagerId;
use muxdock_platform::manager_receipts::messages::{MessageCollection, MessageIntakeError};
use muxdock_platform::manager_receipts::notifications::{
    NotificationCollection, NotificationError,
};
use muxdock_platform::manager_store::ManagerStoreError;
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use serde_json::{Value, json};

const MODE: &str = "--manager-collect-receipts";
const REGISTRY: &str = "--manager-registry";
const MANAGER: &str = "--manager-id";
const RUN: &str = "--manager-run-id";
const MAX_RUN_ID_BYTES: usize = 512;
const MAX_RESULT_BYTES: usize = 16 * 1024;
const USAGE: &str = "expected --manager-collect-receipts --manager-registry <absolute existing directory> --manager-id <Manager ID> --manager-run-id <original Run ID>";

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    registry: PathBuf,
    manager_id: ManagerId,
    run_id: RunId,
}

struct Scope {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    run: RunRef,
}

pub fn parse(args: &[OsString]) -> Result<Option<Config>, &'static str> {
    if !args.iter().any(|arg| {
        let bytes = arg.as_encoded_bytes();
        bytes.starts_with(b"--manager-collect") || bytes.starts_with(b"--manager-run")
    }) {
        return Ok(None);
    }
    let mut mode = false;
    let mut registry = None;
    let mut manager_id = None;
    let mut run_id = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == MODE && !mode {
            mode = true;
        } else if arg == REGISTRY && registry.is_none() {
            let path = PathBuf::from(args.next().ok_or(USAGE)?);
            if !path.is_absolute() {
                return Err("collection registry must be absolute");
            }
            registry = Some(path);
        } else if arg == MANAGER && manager_id.is_none() {
            let id = args.next().and_then(|v| v.to_str()).ok_or(USAGE)?;
            manager_id = Some(ManagerId::new(id.into()).map_err(|_| "invalid Manager ID")?);
        } else if arg == RUN && run_id.is_none() {
            let id = args.next().and_then(|v| v.to_str()).ok_or(USAGE)?;
            if id.trim().is_empty() || id.len() > MAX_RUN_ID_BYTES || id.contains('\0') {
                return Err("invalid or oversized original Run ID");
            }
            run_id = Some(RunId(id.into()));
        } else {
            return Err(USAGE);
        }
    }
    if !mode {
        return Err(USAGE);
    }
    Ok(Some(Config {
        registry: registry.ok_or(USAGE)?,
        manager_id: manager_id.ok_or(USAGE)?,
        run_id: run_id.ok_or(USAGE)?,
    }))
}

impl Config {
    fn open(self) -> Result<Scope, &'static str> {
        let root = std::fs::canonicalize(self.registry)
            .map_err(|_| "collection registry is unavailable")?;
        let store = FileManagerWorkspaces::at(root);
        // Admission is read-only, including for unknown IDs and copied records.
        let saved = store
            .load(&self.manager_id)
            .map_err(|_| "original Manager is unavailable")?;
        let run = saved
            .ledger()
            .runs()
            .get(&self.run_id)
            .ok_or("original Run is unavailable")?;
        if let Some(location) = &run.receipt_location
            && Path::new(&location.intent.manager_record_path)
                != store
                    .root()
                    .join(format!("{}.json", self.manager_id.as_str()))
        {
            return Err("collection requires the original Manager record scope");
        }
        let reference = RunRef {
            run_id: self.run_id,
            task_revision: run.task_revision,
            launch_id: run.session.launch_id.clone(),
        };
        Ok(Scope {
            store,
            manager_id: self.manager_id,
            run: reference,
        })
    }

    pub fn run(self) -> i32 {
        let scope = match self.open() {
            Ok(scope) => scope,
            Err(error) => {
                eprintln!("[manager-collection] {error}");
                return 2;
            }
        };
        let collected =
            crate::manager_native::collect_registered(&scope.store, &scope.manager_id, &scope.run);
        let failed = collected.receipts.is_err()
            || collected.messages.is_err()
            || collected.receipt_notifications.is_err();
        let receipt_result = match collected.receipts {
            Ok(accepted) => json!({"status":"ok", "accepted":accepted}),
            Err(error) => json!({"status":"error", "error":category(&error), "accepted":null}),
        };
        let result = json!({
            "version":1, "collection_only":true,
            "manager_id":scope.manager_id.as_str(), "run_id":scope.run.run_id.0,
            "native_observations":{"status":"unavailable", "reason":"no_owned_runtime"},
            "receipts":receipt_result,
            "messages":messages(collected.messages),
            "receipt_notifications":notifications(collected.receipt_notifications),
        });
        // IDs are bounded at admission; no arbitrary file/native contents enter
        // this response. A future oversized response still fails, never truncates.
        if write_result(&result, &mut std::io::stdout().lock()).is_err() {
            eprintln!("[manager-collection] result publication failed; earlier commits may exist");
            return 1;
        }
        i32::from(failed)
    }
}

fn messages(result: Result<MessageCollection, MessageIntakeError>) -> Value {
    let (progress, error) = match result {
        Ok(progress) => (progress, None),
        Err(error) => (error.progress, Some(category(&error.cause))),
    };
    json!({
        "status":if error.is_some() {"error"} else {"ok"}, "error":error,
        "accepted":progress.accepted, "audited":progress.audited,
        "next_sequence":progress.next_sequence,
    })
}

fn notifications(result: Result<NotificationCollection, NotificationError>) -> Value {
    let (progress, error) = match result {
        Ok(progress) => (progress, None),
        Err(error) => (error.progress, Some(category(&error.cause))),
    };
    json!({
        "status":if error.is_some() {"error"} else {"ok"}, "error":error,
        "created":progress.created, "existing":progress.existing,
        "missing_receipts":progress.missing_receipts,
    })
}

fn category(error: &ManagerStoreError) -> &'static str {
    match error {
        ManagerStoreError::InvalidPath => "invalid_path",
        ManagerStoreError::Busy => "busy",
        ManagerStoreError::TooLarge => "too_large",
        ManagerStoreError::Format(_) => "invalid_record",
        ManagerStoreError::Ledger(_) => "ledger_rejected",
        ManagerStoreError::Workspace(_) => "workspace_rejected",
        ManagerStoreError::Io(_) => "io",
    }
}

fn write_result(result: &Value, output: &mut impl Write) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(result).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RESULT_BYTES {
        return Err(std::io::Error::other("collection result exceeds bound"));
    }
    output.write_all(&bytes)?;
    output.flush()
}

#[cfg(test)]
#[path = "manager_collect_cli_tests.rs"]
mod tests;
