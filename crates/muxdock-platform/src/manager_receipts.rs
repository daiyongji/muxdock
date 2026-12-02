//! Bounded local native receipt intake. Files are reports, never input permits
//! or evidence that a tool stopped. Only an explicitly created Run inbox is read.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::manager_receipt_directory::ReceiptDirectory;

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, LocationSnapshot, OperationId, Run, RunRef, SessionSnapshot,
    TaskId,
};
use muxdock_core::manager_workspace::ManagerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manager_dispatcher::DispatchTarget;
#[cfg(test)]
use crate::manager_store::write_document;
use crate::manager_store::{ManagerStoreError, read_document};
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

#[path = "manager_receipt_registration.rs"]
pub(crate) mod registration;

#[path = "manager_message_intake.rs"]
pub mod messages;

#[path = "manager_receipt_notifications.rs"]
pub mod notifications;

pub const MAX_RECEIPT_BYTES: usize = 64 * 1024;

/// Publish by writing a temporary file then renaming it to 00000001.json
/// (Started) or 00000002.json (Result). No model-supplied paths are followed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeReceipt {
    pub version: u32,
    pub manager_id: ManagerId,
    pub task_id: TaskId,
    pub run: RunRef,
    pub event_id: String,
    pub sequence: u32,
    pub payload: ReceiptPayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReceiptPayload {
    Started,
    Result { report: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxIdentity {
    version: u32,
    manager_id: ManagerId,
    task_id: TaskId,
    run: RunRef,
    location: LocationSnapshot,
    session: SessionSnapshot,
    input_sha256: String,
}

impl InboxIdentity {
    fn for_run(manager_id: &ManagerId, reference: &RunRef, run: &Run) -> Self {
        Self {
            version: 1,
            manager_id: manager_id.clone(),
            task_id: run.task_id.clone(),
            run: reference.clone(),
            location: run.location.clone(),
            session: run.session.clone(),
            input_sha256: input_digest(run.input.as_bytes()),
        }
    }
}

/// A host-owned capability, constructed before launching this Run. Recovery
/// must independently establish which original inbox to reopen; there is no
/// "search newest file" or model-facing attach operation.
pub struct NativeReceiptInbox {
    directory: PathBuf,
    identity: InboxIdentity,
    registered: Option<Arc<registration::RegisteredInbox>>,
}

#[must_use]
pub fn run_inbox_path(root: &Path, target: &DispatchTarget) -> PathBuf {
    root.join(run_inbox_name(&target.manager_id, &target.run))
}

fn run_inbox_name(manager_id: &ManagerId, run: &RunRef) -> String {
    // Length prefixes keep arbitrary ledger IDs unambiguous (including NULs).
    let key = format!(
        "{}:{}{}:{}{}:{}",
        manager_id.as_str().len(),
        manager_id.as_str(),
        run.run_id.0.len(),
        run.run_id.0,
        run.launch_id.len(),
        run.launch_id
    );
    format!("run-{}", input_digest(key.as_bytes()))
}

fn receipt_source(manager_id: &ManagerId, run: &RunRef, sequence: u32) -> EventId {
    EventId(format!(
        "native-receipt:{}:{sequence}",
        run_inbox_name(manager_id, run)
    ))
}

impl NativeReceiptInbox {
    /// Reopen the explicit original Run's existing report inbox after restart.
    /// Missing/partial identities fail closed. This creates no directory, process,
    /// hook endpoint or input controller; current membership is not a report gate.
    /// The root comes from the host's original configuration, never model output.
    pub fn reopen(
        store: &FileManagerWorkspaces,
        manager_id: &ManagerId,
        reference: &RunRef,
        root: &Path,
    ) -> Result<Self, ManagerStoreError> {
        if !root.is_absolute() {
            return Err(ManagerStoreError::InvalidPath);
        }
        let saved = store.locked(manager_id)?;
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&reference.run_id)
            .ok_or_else(|| invalid("unknown original receipt Run"))?;
        if !run.native_launch_attempted
            || run.task_revision != reference.task_revision
            || run.session.launch_id != reference.launch_id
        {
            return Err(invalid(
                "receipt recovery requires the original attempted launch",
            ));
        }
        if let Some(location) = &run.receipt_location {
            let explicit = ReceiptDirectory::capture(root)?;
            if explicit.identity() != &location.intent.root {
                return Err(invalid(
                    "explicit receipt root does not match persisted location",
                ));
            }
            return registration::reopen(&saved, reference, location);
        }
        let target = DispatchTarget {
            manager_id: manager_id.clone(),
            configuration_revision: saved.snapshot().revision(),
            run: reference.clone(),
        };
        let inbox = Self {
            registered: None,
            directory: run_inbox_path(&fs::canonicalize(root)?, &target),
            identity: InboxIdentity {
                version: 1,
                manager_id: manager_id.clone(),
                task_id: run.task_id.clone(),
                run: reference.clone(),
                location: run.location.clone(),
                session: run.session.clone(),
                input_sha256: input_digest(run.input.as_bytes()),
            },
        };
        inbox.check_saved(&saved)?;
        Ok(inbox)
    }

    /// Recover collection only from the original Run's completed durable location.
    /// Legacy and incomplete locations fail without creating any inbox or runtime.
    pub fn reopen_registered(
        store: &FileManagerWorkspaces,
        manager_id: &ManagerId,
        reference: &RunRef,
    ) -> Result<Self, ManagerStoreError> {
        let saved = store.locked(manager_id)?;
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&reference.run_id)
            .ok_or_else(|| invalid("unknown original receipt Run"))?;
        if !run.native_launch_attempted
            || run.task_revision != reference.task_revision
            || run.session.launch_id != reference.launch_id
        {
            return Err(invalid(
                "receipt recovery requires the original attempted launch",
            ));
        }
        let location = run.receipt_location.as_ref()
            .ok_or_else(|| invalid("original Run has no persistent receipt location; explicit legacy recovery required"))?;
        registration::reopen(&saved, reference, location)
    }

    #[cfg(test)] // Legacy unregistered inbox fixture; production launch always registers.
    pub(crate) fn create(
        root: &Path,
        target: &DispatchTarget,
        run: &Run,
    ) -> Result<Self, ManagerStoreError> {
        if !root.is_absolute() {
            return Err(ManagerStoreError::InvalidPath);
        }
        fs::create_dir_all(root)?;
        let directory = run_inbox_path(&fs::canonicalize(root)?, target);
        // No-clobber directory creation rejects old, partial or foreign inboxes.
        fs::create_dir(&directory)?;
        let identity = InboxIdentity {
            version: 1,
            manager_id: target.manager_id.clone(),
            task_id: run.task_id.clone(),
            run: target.run.clone(),
            location: run.location.clone(),
            session: run.session.clone(),
            input_sha256: input_digest(run.input.as_bytes()),
        };
        write_document(&directory.join("identity.json"), &identity, true)?;
        Ok(Self {
            directory,
            identity,
            registered: None,
        })
    }

    pub(crate) fn verify_command_scope(
        &self,
        saved: &crate::manager_workspace_store::LockedManagerWorkspace,
    ) -> Result<(), ManagerStoreError> {
        self.check_saved(saved)
    }

    pub(crate) fn create_command_file(
        &self,
        name: &str,
    ) -> Result<std::fs::File, ManagerStoreError> {
        if !matches!(
            name,
            "native-stdout.jsonl"
                | "native-stderr.log"
                | "native-command.json"
                | "native-task.md"
                | "native-interactive-hooks.json"
                | "native-terminal.log"
        ) {
            return Err(ManagerStoreError::InvalidPath);
        }
        self.check_identity()?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.directory.join(name))?;
        self.check_identity()?;
        Ok(file)
    }
    pub(crate) fn publish_command_receipt(
        &self,
        store: &FileManagerWorkspaces,
        receipt: &NativeReceipt,
    ) -> Result<(), ManagerStoreError> {
        let saved = store.locked(&self.identity.manager_id)?;
        self.check_saved(&saved)?;
        if receipt.manager_id != self.identity.manager_id
            || receipt.task_id != self.identity.task_id
            || receipt.run != self.identity.run
        {
            return Err(invalid("foreign native command receipt"));
        }
        let path = self.directory.join(format!("{:08}.json", receipt.sequence));
        let bytes = serde_json::to_vec(receipt).map_err(|error| invalid(&error.to_string()))?;
        if bytes.len() > 65536 {
            return Err(ManagerStoreError::TooLarge);
        }
        if path.exists() {
            if read_receipt(&path)?.as_deref() != Some(bytes.as_slice()) {
                return Err(invalid("native receipt slot already exists"));
            }
        } else {
            crate::manager_store::write_document(&path, receipt, true)?;
        }
        self.check_saved(&saved)?;
        Ok(())
    }
    pub(crate) fn command_log(&self) -> Result<String, ManagerStoreError> {
        self.check_identity()?;
        let registered = self
            .registered
            .as_ref()
            .ok_or_else(|| invalid("command log requires its registered original directory"))?;
        let out = registered
            .leaf
            .read_shared_source("native-stdout.jsonl", 4 * 1024 * 1024)?
            .or(registered
                .leaf
                .read_shared_source("native-terminal.log", 4 * 1024 * 1024)?)
            .unwrap_or_default();
        let err = registered
            .leaf
            .read_shared_source("native-stderr.log", 4 * 1024 * 1024)?
            .unwrap_or_default();
        let mut text = String::from_utf8_lossy(&out).into_owned();
        if !err.is_empty() {
            text.push_str("\n--- native stderr ---\n");
            text.push_str(&String::from_utf8_lossy(&err));
        }
        self.check_identity()?;
        Ok(text)
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Poll at most two known files, in sequence. Missing files are pending;
    /// malformed/foreign/changed receipts are errors and never get acknowledged.
    /// File I/O belongs on a worker. Callers schedule/back off/cancel between polls.
    pub fn collect(&self, store: &FileManagerWorkspaces) -> Result<usize, ManagerStoreError> {
        let mut saved = store.locked(&self.identity.manager_id)?;
        self.check_saved(&saved)?;
        let mut collected = 0;
        for sequence in 1..=2 {
            let source = receipt_source(&self.identity.manager_id, &self.identity.run, sequence);
            let Some(bytes) = self.read_file(&format!("{sequence:08}.json"))? else {
                if saved.snapshot().ledger().decision(&source).is_some() {
                    continue;
                }
                break;
            };
            self.check_saved(&saved)?;
            let receipt: NativeReceipt =
                serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?;
            self.validate(&receipt, sequence)?;
            let rationale = serde_json::to_string(&receipt).map_err(|e| invalid(&e.to_string()))?;
            if saved.snapshot().ledger().decision(&source).is_some() {
                let old = saved
                    .snapshot()
                    .ledger()
                    .history()
                    .iter()
                    .find(|d| d.source_event == source)
                    .ok_or_else(|| invalid("receipt decision history missing"))?;
                if old.rationale != rationale {
                    return Err(invalid("published receipt changed after acceptance"));
                }
                continue;
            }
            if sequence == 2 {
                let first_source = receipt_source(&self.identity.manager_id, &self.identity.run, 1);
                let first = saved
                    .snapshot()
                    .ledger()
                    .history()
                    .iter()
                    .find(|decision| decision.source_event == first_source)
                    .ok_or_else(|| invalid("first receipt is not committed"))?;
                let first: NativeReceipt = serde_json::from_str(&first.rationale)
                    .map_err(|_| invalid("first receipt history is invalid"))?;
                if first.event_id == receipt.event_id {
                    return Err(invalid("receipt event ID reused for a different sequence"));
                }
            }
            let change = match receipt.payload {
                ReceiptPayload::Started => Change::Started { run: receipt.run },
                ReceiptPayload::Result { report } => Change::Report {
                    run: receipt.run,
                    report,
                },
            };
            let revision = saved.snapshot().ledger().revision();
            let configuration_revision = saved.snapshot().revision();
            self.check_saved(&saved)?;
            saved.transact(
                configuration_revision,
                DecisionRequest {
                    operation_id: OperationId(source.0.clone()),
                    source_event: source,
                    expected_revision: revision,
                    rationale,
                    changes: vec![change],
                },
            )?;
            collected += 1;
        }
        self.check_saved(&saved)?;
        Ok(collected)
    }

    fn check_run(&self, run: &Run) -> Result<(), ManagerStoreError> {
        if run.task_id != self.identity.task_id
            || run.location != self.identity.location
            || run.session != self.identity.session
            || run.task_revision != self.identity.run.task_revision
            || input_digest(run.input.as_bytes()) != self.identity.input_sha256
        {
            return Err(invalid("receipt inbox does not match original Run"));
        }
        Ok(())
    }

    fn check_identity(&self) -> Result<(), ManagerStoreError> {
        if let Some(registered) = &self.registered {
            registered.registry.revalidate()?;
            registered.root.revalidate()?;
            registered.leaf.revalidate()?;
            let bytes = registered
                .leaf
                .read("identity.json", crate::manager_store::MAX_LEDGER_BYTES)?
                .ok_or_else(|| invalid("original receipt identity is missing"))?;
            let stored: InboxIdentity =
                serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?;
            return if stored == self.identity {
                Ok(())
            } else {
                Err(invalid("receipt inbox identity changed"))
            };
        }
        if !fs::symlink_metadata(&self.directory)?.file_type().is_dir()
            || fs::canonicalize(&self.directory)? != self.directory
        {
            return Err(invalid(
                "receipt inbox directory was replaced or redirected",
            ));
        }
        let stored: InboxIdentity = read_document(&self.directory.join("identity.json"))?;
        if stored != self.identity {
            return Err(invalid("receipt inbox identity changed"));
        }
        Ok(())
    }

    fn check_saved(&self, saved: &LockedManagerWorkspace) -> Result<(), ManagerStoreError> {
        if saved.snapshot().id() != &self.identity.manager_id {
            return Err(invalid("foreign receipt Manager"));
        }
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&self.identity.run.run_id)
            .ok_or_else(|| invalid("receipt Run no longer exists"))?;
        self.check_run(run)?;
        match (&self.registered, &run.receipt_location) {
            (Some(registered), Some(location))
                if &registered.location == location
                    && saved.record_path() == Path::new(&location.intent.manager_record_path) =>
            {
                registration::check_current_record(&registered.registry, saved)?;
            }
            (None, None) => {}
            _ => {
                return Err(invalid(
                    "receipt access does not match the persisted original location",
                ));
            }
        }
        self.check_identity()
    }

    fn read_file(&self, name: &str) -> Result<Option<Vec<u8>>, ManagerStoreError> {
        if let Some(registered) = &self.registered {
            Ok(registered.leaf.read(name, MAX_RECEIPT_BYTES)?)
        } else {
            read_receipt(&self.directory.join(name))
        }
    }

    fn message_directory(&self) -> Result<Option<Arc<ReceiptDirectory>>, ManagerStoreError> {
        let leaf = if let Some(registered) = &self.registered {
            Arc::clone(&registered.leaf)
        } else {
            ReceiptDirectory::capture(&self.directory)?
        };
        match leaf.child("messages".as_ref()) {
            Ok(directory) => Ok(Some(directory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn validate(&self, receipt: &NativeReceipt, sequence: u32) -> Result<(), ManagerStoreError> {
        validate_receipt(
            receipt,
            &self.identity.manager_id,
            &self.identity.task_id,
            &self.identity.run,
            sequence,
        )
    }
}

fn validate_receipt(
    receipt: &NativeReceipt,
    manager_id: &ManagerId,
    task_id: &TaskId,
    run: &RunRef,
    sequence: u32,
) -> Result<(), ManagerStoreError> {
    let expected_kind = matches!(
        (&receipt.payload, sequence),
        (ReceiptPayload::Started, 1) | (ReceiptPayload::Result { .. }, 2)
    );
    if receipt.version != 1
        || &receipt.manager_id != manager_id
        || &receipt.task_id != task_id
        || &receipt.run != run
        || receipt.sequence != sequence
        || !expected_kind
        || receipt.event_id.is_empty()
        || receipt.event_id.len() > 128
        || !receipt
            .event_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    {
        return Err(invalid(
            "foreign or invalid native receipt identity/version/sequence",
        ));
    }
    if let ReceiptPayload::Result { report } = &receipt.payload
        && report.trim().is_empty()
    {
        return Err(invalid("empty native result report"));
    }
    Ok(())
}

fn input_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn invalid(reason: &str) -> ManagerStoreError {
    ManagerStoreError::Format(reason.into())
}

pub(crate) fn read_receipt(path: &Path) -> Result<Option<Vec<u8>>, ManagerStoreError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(invalid("native observation must be a regular file"));
        }
        Ok(_) => {}
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_RECEIPT_BYTES as u64 {
        return Err(invalid("native observation is not a bounded regular file"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_RECEIPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_RECEIPT_BYTES {
        return Err(invalid("native observation exceeds 64 KiB"));
    }
    Ok(Some(bytes))
}
