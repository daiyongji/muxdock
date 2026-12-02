//! Cooperative directory reservations within one explicit Manager registry.
//!
//! First claims use registry -> Manager locking; the global lock is released
//! before native I/O. Claims are durable facts, not OS containment or cessation.

use std::fs::{self, File};
use std::path::Path;

use crate::manager_receipts::registration::PendingReceiptInbox;

use muxdock_core::manager::{Change, DecisionRequest, Delivery, ExecutionHost, Run};
use muxdock_core::manager_directory::LocalDirectoryIdentity;
use muxdock_core::manager_dispatch::NativeInputEvent;
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace};

use crate::manager_dispatcher::{DispatchError, DispatchTarget};
use crate::manager_local_directory::{VerifiedLocalDirectory, same_claimed_directory_name};
use crate::manager_store::acquire_lock;
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

const MAX_DIRECTORY_ENTRIES: usize = 16_384;
const MAX_DIRECTORY_MANAGERS: usize = 4096;

/// Only this coordinator can construct a start after OS and registry checks.
/// This token cannot be fabricated from a model-supplied event or identity.
pub struct CoordinatedManagerStart(DecisionRequest);
impl CoordinatedManagerStart {
    pub(crate) fn into_request(self) -> DecisionRequest {
        self.0
    }
}

pub struct CoordinatedReceiptStart(DecisionRequest);
impl CoordinatedReceiptStart {
    pub(crate) fn into_request(self) -> DecisionRequest {
        self.0
    }
}

pub struct DirectoryStartGuard {
    store: FileManagerWorkspaces,
    registry: Option<File>,
    manager: LockedManagerWorkspace,
}

impl DirectoryStartGuard {
    /// The native launch caller must use this before taking its Manager lock.
    /// Capture and validate the requested directory after inspecting snapshot().
    pub fn acquire(
        store: &FileManagerWorkspaces,
        manager_id: &ManagerId,
    ) -> Result<Self, DispatchError> {
        if !store.root().is_absolute() {
            return Err(DispatchError::Blocked(
                "directory registry must be absolute",
            ));
        }
        let store = FileManagerWorkspaces::at(
            fs::canonicalize(store.root()).map_err(DispatchError::Encoding)?,
        );
        // Same lock as FileManagerWorkspaces::create. No registry records can be
        // added by a cooperating creator while the complete scope is scanned.
        let registry = acquire_lock(&store.root().join("registry"))?;
        let manager = store.locked(manager_id)?;
        Ok(Self {
            store,
            registry: Some(registry),
            manager,
        })
    }

    /// A preliminary read only chooses lock order. Recheck the immutable claim
    /// after taking the Manager lock; never acquire registry while holding it.
    pub fn for_input(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
    ) -> Result<Self, DispatchError> {
        let advisory = store.load(&target.manager_id)?;
        let claimed = original_run(&advisory, target)?.local_directory.is_some();
        if !claimed {
            return Self::acquire(store, &target.manager_id);
        }
        let manager = store.locked(&target.manager_id)?;
        if original_run(manager.snapshot(), target)?
            .local_directory
            .is_none()
        {
            return Err(DispatchError::Blocked(
                "original directory claim disappeared",
            ));
        }
        Ok(Self {
            store: store.clone(),
            registry: None,
            manager,
        })
    }

    pub fn snapshot(&self) -> &ManagerWorkspace {
        self.manager.snapshot()
    }

    pub fn manager(&self) -> &LockedManagerWorkspace {
        &self.manager
    }

    /// Save exactly one original launch or Writing start. This method adds Bind
    /// only for a fresh unattempted Run, rejects source replay, then returns the
    /// still-held Manager lock while releasing the registry lock before I/O.
    pub fn commit_start(
        mut self,
        target: &DispatchTarget,
        verified: &VerifiedLocalDirectory,
        mut request: DecisionRequest,
    ) -> Result<LockedManagerWorkspace, DispatchError> {
        let before = self.snapshot().ledger().revision();
        let fresh = self.prepare_start(target, verified, &mut request)?;
        let receipt = if fresh {
            self.manager
                .transact_directory_start(target.configuration_revision, request)?
        } else {
            self.manager
                .transact(target.configuration_revision, request)?
        };
        if receipt.revision != before + 1 || self.snapshot().ledger().revision() != before + 1 {
            return Err(DispatchError::Blocked(
                "directory start was not newly committed",
            ));
        }
        drop(self.registry.take());
        Ok(self.manager)
    }

    fn prepare_start(
        &self,
        target: &DispatchTarget,
        verified: &VerifiedLocalDirectory,
        request: &mut DecisionRequest,
    ) -> Result<bool, DispatchError> {
        if self.snapshot().id() != &target.manager_id
            || self.snapshot().revision() != target.configuration_revision
        {
            return Err(DispatchError::Blocked(
                "directory start Manager scope changed",
            ));
        }
        let [
            Change::BeginNativeLaunch { run: started }
            | Change::NativeInput {
                run: started,
                event: NativeInputEvent::Begin { .. },
            },
        ] = request.changes.as_slice()
        else {
            return Err(DispatchError::Blocked(
                "directory start requires one original launch or Writing event",
            ));
        };
        if started != &target.run {
            return Err(DispatchError::Blocked(
                "directory start references another Run",
            ));
        }
        if self
            .snapshot()
            .ledger()
            .decision(&request.source_event)
            .is_some()
        {
            return Err(DispatchError::Blocked(
                "replayed directory start is not I/O permission",
            ));
        }
        let run = original_run(self.snapshot(), target)?;
        verify_run_path(run, verified)?;
        let fresh = if let Some(identity) = &run.local_directory {
            verify_claim(identity, verified)?;
            false
        } else {
            if self.registry.is_none() || attempted(run) || run.stopped_evidence.is_some() {
                return Err(DispatchError::Blocked(
                    "legacy or attempted Run cannot gain a directory claim",
                ));
            }
            self.scan_registry(Some(target), verified.identity())?;
            request.changes.insert(
                0,
                Change::BindLocalDirectory {
                    run: target.run.clone(),
                    identity: verified.identity().clone(),
                },
            );
            true
        };
        verified.revalidate().map_err(DispatchError::Encoding)?;
        Ok(fresh)
    }

    /// Dedicated native launch entry: keep the ordinary start shape strict, then
    /// add an OS-captured routing intent before its Begin using a private token.
    pub(crate) fn commit_registered_launch(
        mut self,
        target: &DispatchTarget,
        verified: &VerifiedLocalDirectory,
        root: &Path,
        mut request: DecisionRequest,
    ) -> Result<(LockedManagerWorkspace, PendingReceiptInbox), DispatchError> {
        if !matches!(
            request.changes.as_slice(),
            [Change::BeginNativeLaunch { .. }]
        ) {
            return Err(DispatchError::Blocked(
                "registered receipt start requires one native launch",
            ));
        }
        self.prepare_start(target, verified, &mut request)?;
        let protocol_aware = original_run(self.snapshot(), target)?
            .worker_protocol
            .is_some();
        let pending = if protocol_aware {
            let pending = PendingReceiptInbox::prepare(root, target, &self.manager, false)?;
            insert_receipt_intent(&mut request, target, &pending);
            Some(pending)
        } else {
            None
        };
        // Protocol-aware roots are existing/read-only. Legacy roots may still be
        // created, but only after budget/cancellation/core admission succeeds.
        let mut candidate = self.snapshot().clone();
        candidate
            .transact(target.configuration_revision, request.clone())
            .map_err(crate::manager_store::ManagerStoreError::from)?;
        let pending = if let Some(pending) = pending {
            pending
        } else {
            let pending = PendingReceiptInbox::prepare(root, target, &self.manager, true)?;
            insert_receipt_intent(&mut request, target, &pending);
            pending
        };
        verified.revalidate().map_err(DispatchError::Encoding)?;
        pending.revalidate(&self.manager)?;
        let before = self.snapshot().ledger().revision();
        let receipt = self.manager.transact_registered_receipt_start(
            target.configuration_revision,
            CoordinatedReceiptStart(request),
        )?;
        if receipt.revision != before + 1 || self.snapshot().ledger().revision() != before + 1 {
            return Err(DispatchError::Blocked(
                "registered launch was not newly committed",
            ));
        }
        drop(self.registry.take());
        Ok((self.manager, pending))
    }

    /// Start a distinct native Manager actor, never a synthetic Task/Run. The
    /// existing Manager lock remains held for owned spawn and its first receipt.
    pub fn commit_manager_start(
        mut self,
        verified: &VerifiedLocalDirectory,
        request: DecisionRequest,
    ) -> Result<LockedManagerWorkspace, DispatchError> {
        if self.registry.is_none() {
            return Err(DispatchError::Blocked(
                "Manager start requires the registry lock",
            ));
        }
        let [Change::BeginManagerSession { launch }] = request.changes.as_slice() else {
            return Err(DispatchError::Blocked(
                "Manager start requires one original actor start",
            ));
        };
        if self
            .snapshot()
            .ledger()
            .decision(&request.source_event)
            .is_some()
        {
            return Err(DispatchError::Blocked(
                "replayed Manager start is not spawn permission",
            ));
        }
        let workspace = &self.snapshot().settings().workspace;
        if &launch.workspace != workspace || &launch.directory != verified.identity() {
            return Err(DispatchError::Blocked(
                "Manager start does not match its original workspace witness",
            ));
        }
        let original =
            VerifiedLocalDirectory::capture(workspace).map_err(DispatchError::Encoding)?;
        verify_claim(original.identity(), verified)?;
        original.revalidate().map_err(DispatchError::Encoding)?;
        verified.revalidate().map_err(DispatchError::Encoding)?;
        let configuration_revision = self.snapshot().revision();
        let before = self.snapshot().ledger().revision();
        // Budget and every core rule are checked on a candidate before saving
        // or returning any permission to spawn. No Worker action may result.
        let mut candidate = self.snapshot().clone();
        let preview = candidate
            .transact(configuration_revision, request.clone())
            .map_err(crate::manager_store::ManagerStoreError::from)?;
        if !preview.actions.is_empty() || preview.revision != before + 1 {
            return Err(DispatchError::Blocked(
                "Manager start candidate was not a new actor-only decision",
            ));
        }
        self.scan_registry(None, verified.identity())?;
        verified.revalidate().map_err(DispatchError::Encoding)?;
        let receipt = self.manager.transact_manager_session_start(
            configuration_revision,
            CoordinatedManagerStart(request),
        )?;
        if receipt.revision != before + 1 || self.snapshot().ledger().revision() != before + 1 {
            return Err(DispatchError::Blocked(
                "Manager start was not newly committed",
            ));
        }
        drop(self.registry.take());
        Ok(self.manager)
    }

    fn scan_registry(
        &self,
        target: Option<&DispatchTarget>,
        identity: &LocalDirectoryIdentity,
    ) -> Result<(), DispatchError> {
        self.scan_registry_limited(
            target,
            identity,
            MAX_DIRECTORY_ENTRIES,
            MAX_DIRECTORY_MANAGERS,
        )
    }

    fn scan_registry_limited(
        &self,
        target: Option<&DispatchTarget>,
        identity: &LocalDirectoryIdentity,
        entry_limit: usize,
        manager_limit: usize,
    ) -> Result<(), DispatchError> {
        if manager_limit == 0 {
            return Err(DispatchError::Blocked(
                "directory registry Manager limit exceeded",
            ));
        }
        inspect_claims(self.snapshot(), target, identity)?;
        let mut managers = 1; // The held own snapshot is inspected even if its entry vanished.
        let entries = fs::read_dir(self.store.root())
            .map_err(|_| DispatchError::Blocked("directory registry cannot be fully inspected"))?;
        for (index, entry) in entries.enumerate() {
            if index == entry_limit {
                return Err(DispatchError::Blocked(
                    "directory registry entry limit exceeded",
                ));
            }
            let entry = entry
                .map_err(|_| DispatchError::Blocked("directory registry entry unavailable"))?;
            let path = entry.path();
            if !path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let id =
                path.file_stem()
                    .and_then(|value| value.to_str())
                    .ok_or(DispatchError::Blocked(
                        "directory registry record name invalid",
                    ))?;
            let id = ManagerId::new(id.to_owned())
                .map_err(|_| DispatchError::Blocked("directory registry record name invalid"))?;
            if path.file_name().and_then(|value| value.to_str())
                != Some(format!("{}.json", id.as_str()).as_str())
            {
                return Err(DispatchError::Blocked(
                    "directory registry record filename is not canonical",
                ));
            }
            if &id != self.snapshot().id() {
                if managers == manager_limit {
                    return Err(DispatchError::Blocked(
                        "directory registry Manager limit exceeded",
                    ));
                }
                managers += 1;
                let manager = self.store.load(&id).map_err(|_| {
                    DispatchError::Blocked("directory registry contains an unverifiable Manager")
                })?;
                inspect_claims(&manager, target, identity)?;
            }
        }
        Ok(())
    }
}

fn inspect_claims(
    manager: &ManagerWorkspace,
    target: Option<&DispatchTarget>,
    identity: &LocalDirectoryIdentity,
) -> Result<(), DispatchError> {
    // Begin is the permanent claim. PID/binding/direct-exit observations do not
    // establish whole-scope cessation and never remove this actor reservation.
    if let Some(actor) = manager.ledger().manager_session()
        && claim_conflicts(&actor.launch.directory, identity)?
    {
        return Err(DispatchError::Blocked(
            "an original Manager session still reserves this local directory",
        ));
    }
    for (run_id, run) in manager.ledger().runs() {
        if run.location.host != ExecutionHost::Local || run.stopped_evidence.is_some() {
            continue;
        }
        if target.is_some_and(|target| {
            manager.id() == &target.manager_id && run_id == &target.run.run_id
        }) {
            continue;
        }
        if let Some(claim) = &run.local_directory {
            if claim_conflicts(claim, identity)? {
                return Err(DispatchError::Blocked(
                    "another original Run still reserves this local directory",
                ));
            }
        } else if attempted(run) {
            return Err(DispatchError::Blocked(
                "legacy local activity has no verified directory scope",
            ));
        }
    }
    Ok(())
}

fn claim_conflicts(
    claim: &LocalDirectoryIdentity,
    identity: &LocalDirectoryIdentity,
) -> Result<bool, DispatchError> {
    if std::mem::discriminant(&claim.object) != std::mem::discriminant(&identity.object) {
        return Err(DispatchError::Blocked(
            "directory registry contains an unsupported local identity",
        ));
    }
    Ok(claim.same_object(identity)
        || same_claimed_directory_name(&claim.canonical_at_claim, &identity.canonical_at_claim)
            .map_err(|_| DispatchError::Blocked("recorded directory name cannot be compared"))?)
}

fn attempted(run: &Run) -> bool {
    run.native_launch_attempted
        || run.delivery != Delivery::Pending
        || run.native_input.is_some()
        || run.started
        || run.report.is_some()
}

fn insert_receipt_intent(
    request: &mut DecisionRequest,
    target: &DispatchTarget,
    pending: &PendingReceiptInbox,
) {
    let last = request.changes.len() - 1; // The strict start shape retains one final Begin.
    request.changes.insert(
        last,
        Change::RegisterReceiptLocation {
            run: target.run.clone(),
            intent: pending.intent().clone(),
        },
    );
}

fn original_run<'a>(
    manager: &'a ManagerWorkspace,
    target: &DispatchTarget,
) -> Result<&'a Run, DispatchError> {
    let run = manager
        .ledger()
        .runs()
        .get(&target.run.run_id)
        .ok_or(DispatchError::Blocked("directory original Run missing"))?;
    if run.task_revision != target.run.task_revision
        || run.session.launch_id != target.run.launch_id
    {
        return Err(DispatchError::Blocked(
            "directory original Run identity changed",
        ));
    }
    Ok(run)
}

fn verify_run_path(run: &Run, verified: &VerifiedLocalDirectory) -> Result<(), DispatchError> {
    if run.location.host != ExecutionHost::Local {
        return Err(DispatchError::Blocked(
            "local directory guard cannot admit a remote Run",
        ));
    }
    verified.revalidate().map_err(DispatchError::Encoding)?;
    let original = VerifiedLocalDirectory::capture(Path::new(&run.location.directory))
        .map_err(DispatchError::Encoding)?;
    if !original.identity().same_object(verified.identity())
        || !same_claimed_directory_name(
            &original.identity().canonical_at_claim,
            &verified.identity().canonical_at_claim,
        )
        .map_err(DispatchError::Encoding)?
    {
        return Err(DispatchError::Blocked(
            "verified directory does not match original Run path",
        ));
    }
    original.revalidate().map_err(DispatchError::Encoding)
}

fn verify_claim(
    claim: &LocalDirectoryIdentity,
    verified: &VerifiedLocalDirectory,
) -> Result<(), DispatchError> {
    if !claim.same_object(verified.identity())
        || !same_claimed_directory_name(
            &claim.canonical_at_claim,
            &verified.identity().canonical_at_claim,
        )
        .map_err(DispatchError::Encoding)?
    {
        return Err(DispatchError::Blocked("original claimed directory changed"));
    }
    Ok(())
}

/// Existing claims never take the registry lock, but every new physical write
/// must still prove the frozen object and original path match the host witness.
pub fn verify_existing(
    manager: &LockedManagerWorkspace,
    target: &DispatchTarget,
    verified: &VerifiedLocalDirectory,
) -> Result<(), DispatchError> {
    let run = original_run(manager.snapshot(), target)?;
    verify_run_path(run, verified)?;
    let claim = run.local_directory.as_ref().ok_or(DispatchError::Blocked(
        "local native write has no coordinated directory claim",
    ))?;
    verify_claim(claim, verified)
}

#[cfg(test)]
#[path = "manager_directory_coordinator_tests.rs"]
mod tests;
