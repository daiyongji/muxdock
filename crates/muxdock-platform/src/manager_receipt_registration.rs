//! Host-only two-save receipt registration. No constructor from model evidence.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId, RunRef};
use muxdock_core::manager_receipt_location::{ReceiptLocation, ReceiptLocationIntent};
use muxdock_core::manager_workspace::ManagerId;
use muxdock_core::project_catalog::generate_catalog_id;

use super::{InboxIdentity, NativeReceiptInbox, invalid, run_inbox_name};
use crate::manager_dispatcher::DispatchTarget;
use crate::manager_receipt_directory::ReceiptDirectory;
use crate::manager_store::{ManagerStoreError, write_document};
use crate::manager_workspace_store::LockedManagerWorkspace;

pub struct PendingReceiptInbox {
    target: DispatchTarget,
    intent: ReceiptLocationIntent,
    root: Arc<ReceiptDirectory>,
    registry: Arc<ReceiptDirectory>,
}

pub(super) struct RegisteredInbox {
    pub(super) location: ReceiptLocation,
    pub(super) root: Arc<ReceiptDirectory>,
    pub(super) leaf: Arc<ReceiptDirectory>,
    pub(super) registry: Arc<ReceiptDirectory>,
}

/// Created only after no-clobber creation and actual directory observation.
pub struct CreatedReceiptCommit {
    path: PathBuf,
    manager_id: ManagerId,
    request: DecisionRequest,
}
impl CreatedReceiptCommit {
    pub(crate) fn into_parts(self) -> (PathBuf, ManagerId, DecisionRequest) {
        (self.path, self.manager_id, self.request)
    }
}

impl PendingReceiptInbox {
    pub(crate) fn prepare(
        root: &Path,
        target: &DispatchTarget,
        saved: &LockedManagerWorkspace,
        create_root: bool,
    ) -> Result<Self, ManagerStoreError> {
        let registry = ReceiptDirectory::capture(
            saved
                .record_path()
                .parent()
                .ok_or(ManagerStoreError::InvalidPath)?,
        )?;
        let root = if create_root {
            ReceiptDirectory::ensure(root)?
        } else {
            ReceiptDirectory::capture(root)?
        };
        let intent = ReceiptLocationIntent {
            manager_record_path: saved
                .record_path()
                .to_str()
                .ok_or(ManagerStoreError::InvalidPath)?
                .into(),
            root: root.identity().clone(),
            leaf_name: run_inbox_name(&target.manager_id, &target.run),
        };
        Ok(Self {
            target: target.clone(),
            intent,
            root,
            registry,
        })
    }

    pub(crate) fn intent(&self) -> &ReceiptLocationIntent {
        &self.intent
    }

    pub(crate) fn revalidate(
        &self,
        saved: &LockedManagerWorkspace,
    ) -> Result<(), ManagerStoreError> {
        check_current_record(&self.registry, saved)?;
        self.registry.revalidate()?;
        self.root.revalidate()?;
        Ok(())
    }

    pub(crate) fn create_and_commit(
        self,
        saved: &mut LockedManagerWorkspace,
        before_save: impl FnOnce(&Path) -> Result<(), ManagerStoreError>,
    ) -> Result<NativeReceiptInbox, ManagerStoreError> {
        self.check_pending(saved)?;
        let run = saved.snapshot().ledger().runs()[&self.target.run.run_id].clone();
        let leaf = self.root.create_child(self.intent.leaf_name.as_ref())?;
        let identity = InboxIdentity::for_run(&self.target.manager_id, &self.target.run, &run);
        write_document(&leaf.path().join("identity.json"), &identity, true)?;
        let directory = leaf.identity().clone();
        let inbox = NativeReceiptInbox {
            directory: leaf.path().into(),
            identity,
            registered: Some(Arc::new(RegisteredInbox {
                location: ReceiptLocation {
                    intent: self.intent.clone(),
                    created: Some(directory.clone()),
                },
                root: Arc::clone(&self.root),
                leaf,
                registry: Arc::clone(&self.registry),
            })),
        };
        // Private fault seam runs after the complete inbox exists, but before
        // recording creation. Production supplies a no-op.
        before_save(saved.record_path())?;
        self.check_pending(saved)?;
        inbox.check_identity()?;
        let before = saved.snapshot().ledger().revision();
        let source = generate_catalog_id("native-receipt-created");
        let commit = CreatedReceiptCommit {
            path: saved.record_path().into(),
            manager_id: self.target.manager_id.clone(),
            request: DecisionRequest {
                source_event: EventId(source.clone()),
                operation_id: OperationId(source),
                expected_revision: before,
                rationale: "host created and verified the original receipt directory".into(),
                changes: vec![Change::ConfirmReceiptLocation {
                    run: self.target.run,
                    directory,
                }],
            },
        };
        let receipt = saved.transact_receipt_creation(saved.snapshot().revision(), commit)?;
        if receipt.revision != before + 1 || saved.snapshot().ledger().revision() != before + 1 {
            return Err(invalid(
                "replayed receipt creation is not launch permission",
            ));
        }
        inbox.check_saved(saved)?;
        Ok(inbox)
    }

    fn check_pending(&self, saved: &LockedManagerWorkspace) -> Result<(), ManagerStoreError> {
        self.revalidate(saved)?;
        if saved.record_path() != Path::new(&self.intent.manager_record_path)
            || saved.snapshot().id() != &self.target.manager_id
        {
            return Err(invalid("receipt intent belongs to another original record"));
        }
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&self.target.run.run_id)
            .ok_or_else(|| invalid("original receipt Run missing"))?;
        let expected = ReceiptLocation {
            intent: self.intent.clone(),
            created: None,
        };
        if run.task_revision != self.target.run.task_revision
            || run.session.launch_id != self.target.run.launch_id
            || !run.native_launch_attempted
            || run.receipt_location.as_ref() != Some(&expected)
        {
            return Err(invalid(
                "receipt creation requires the saved original intent only",
            ));
        }
        Ok(())
    }
}

pub(super) fn check_current_record(
    registry: &ReceiptDirectory,
    saved: &LockedManagerWorkspace,
) -> Result<(), ManagerStoreError> {
    saved.revalidate_location()?;
    if saved.record_path().parent() != Some(registry.path()) {
        return Err(invalid("original Manager registry scope changed"));
    }
    let name = saved
        .record_path()
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or(ManagerStoreError::InvalidPath)?;
    let bytes = registry
        .read(name, crate::manager_store::MAX_LEDGER_BYTES)?
        .ok_or_else(|| invalid("original Manager record disappeared"))?;
    let current: muxdock_core::manager_workspace::ManagerWorkspace =
        serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?;
    if &current != saved.snapshot() {
        return Err(invalid("original Manager record changed outside its lock"));
    }
    Ok(())
}

pub(super) fn reopen(
    saved: &LockedManagerWorkspace,
    reference: &RunRef,
    location: &ReceiptLocation,
) -> Result<NativeReceiptInbox, ManagerStoreError> {
    let created = location
        .created
        .as_ref()
        .ok_or_else(|| invalid("receipt location creation was not committed"))?;
    if saved.record_path() != Path::new(&location.intent.manager_record_path)
        || location.intent.leaf_name != run_inbox_name(saved.snapshot().id(), reference)
    {
        return Err(invalid(
            "receipt location belongs to another original record or Run",
        ));
    }
    let registry = ReceiptDirectory::capture(
        saved
            .record_path()
            .parent()
            .ok_or(ManagerStoreError::InvalidPath)?,
    )?;
    let root = ReceiptDirectory::capture(Path::new(&location.intent.root.canonical_at_claim))?;
    if root.identity() != &location.intent.root {
        return Err(invalid("original receipt root was replaced"));
    }
    let leaf = root.child(location.intent.leaf_name.as_ref())?;
    if leaf.identity() != created {
        return Err(invalid("original receipt leaf was replaced"));
    }
    let run = saved
        .snapshot()
        .ledger()
        .runs()
        .get(&reference.run_id)
        .ok_or_else(|| invalid("original receipt Run missing"))?;
    let inbox = NativeReceiptInbox {
        directory: leaf.path().into(),
        identity: InboxIdentity::for_run(saved.snapshot().id(), reference, run),
        registered: Some(Arc::new(RegisteredInbox {
            location: location.clone(),
            root,
            leaf,
            registry,
        })),
    };
    inbox.check_saved(saved)?;
    Ok(inbox)
}
