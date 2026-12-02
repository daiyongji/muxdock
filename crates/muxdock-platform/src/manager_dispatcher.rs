//! Controlled first-input dispatcher for a bound native session (ADR-0119).
//!
//! The host owns one controller per real session and supplies verified readiness /
//! consumption observations and production input encoders. No delay or screen-word
//! heuristic is used here. All methods are worker-thread operations. A synchronous
//! writer has no cancellation/timeout guarantee; takeover returns Busy while a
//! write is in progress, and already-started bytes cannot be retracted.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, ExecutionHost, LocationSnapshot, OperationId, Run, RunOrigin,
    RunRef, SessionSnapshot,
};
use muxdock_core::manager_dispatch::{ControlStamp, InputPhase, NativeInputEvent};
use muxdock_core::manager_workspace::ManagerId;
use muxdock_core::project_catalog::generate_catalog_id;

use crate::manager_directory_coordinator::{DirectoryStartGuard, verify_existing};
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

pub const MAX_NATIVE_INPUT_BYTES: usize = 16 * 1024;
pub const MAX_ENCODED_INPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBinding {
    pub location: LocationSnapshot,
    pub session: SessionSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchTarget {
    pub manager_id: ManagerId,
    pub run: RunRef,
    pub configuration_revision: u64,
}

#[derive(Debug)]
pub enum DispatchError {
    Store(ManagerStoreError),
    Busy,
    Blocked(&'static str),
    Encoding(io::Error),
    Uncertain(String),
}
impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => error.fmt(f),
            Self::Busy => f.write_str("session input is busy; takeover or input must wait"),
            Self::Blocked(reason) => f.write_str(reason),
            Self::Encoding(error) => write!(f, "input preparation failed before writing: {error}"),
            Self::Uncertain(reason) => {
                write!(f, "native delivery is uncertain; reconcile first: {reason}")
            }
        }
    }
}
impl std::error::Error for DispatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Encoding(error) => Some(error),
            _ => None,
        }
    }
}
impl From<ManagerStoreError> for DispatchError {
    fn from(value: ManagerStoreError) -> Self {
        Self::Store(value)
    }
}

struct InputState<W> {
    writer: W,
    stamp: ControlStamp,
    automatic: bool,
    active: Option<DispatchTarget>,
}

/// Owns the automatic and human input path for one live writer. Wrap in Arc to
/// share; do not create competing controllers from cloned handles to one PTY.
/// Construction always allocates a fresh controller identity, so recovered
/// Writing/Written/Consumed/Submitting states cannot silently resume sending.
pub struct ControlledInput<W: Write + Send> {
    binding: InputBinding,
    owned_provenance: Option<OwnedInputProvenance>,
    state: Mutex<InputState<W>>,
}

struct OwnedInputProvenance {
    record_path: PathBuf,
    manager_id: ManagerId,
    run: RunRef,
}

impl<W: Write + Send> ControlledInput<W> {
    /// Generic writer source. Matching binding strings cannot grant automatic
    /// access to a Run that requires an actually owned fresh native child.
    #[must_use]
    pub fn new(binding: InputBinding, writer: W) -> Self {
        Self::with_provenance(binding, writer, None)
    }

    /// Only the native lifecycle calls this after creating its owned child and
    /// acquiring its strict writer/reader handles. No model-facing constructor
    /// or saved identity can manufacture this immutable Manager/Run provenance.
    /// The record path comes from the still-held original Manager lock. Atomic
    /// snapshot replacement keeps that path; copying a registry does not.
    pub(crate) fn new_owned(
        binding: InputBinding,
        writer: W,
        target: &DispatchTarget,
        record_path: &Path,
    ) -> Self {
        Self::with_provenance(
            binding,
            writer,
            Some(OwnedInputProvenance {
                record_path: record_path.to_owned(),
                manager_id: target.manager_id.clone(),
                run: target.run.clone(),
            }),
        )
    }

    fn with_provenance(
        binding: InputBinding,
        writer: W,
        owned_provenance: Option<OwnedInputProvenance>,
    ) -> Self {
        Self {
            binding,
            owned_provenance,
            state: Mutex::new(InputState {
                writer,
                stamp: ControlStamp {
                    controller_id: generate_catalog_id("input-controller"),
                    generation: 1,
                },
                automatic: true,
                active: None,
            }),
        }
    }

    pub fn automatic_stamp(&self) -> Result<ControlStamp, DispatchError> {
        let state = self.lock()?;
        if !state.automatic {
            return Err(DispatchError::Blocked("session is human-owned"));
        }
        Ok(state.stamp.clone())
    }

    /// Revoke outstanding automatic work before giving a human the writer.
    /// A Busy result means takeover has not happened; do not bypass this writer.
    pub fn take_over(&self) -> Result<(), DispatchError> {
        let mut state = self.lock()?;
        revoke(&mut state)
    }

    /// Local terminal and Live Remote adapters must route manual bytes here.
    /// GUI/remote input plumbing is a later integration step.
    pub fn write_human(&self, bytes: &[u8]) -> Result<(), DispatchError> {
        let mut state = self.lock()?;
        revoke(&mut state)?;
        state
            .writer
            .write_all(bytes)
            .and_then(|()| state.writer.flush())
            .map_err(|error| DispatchError::Uncertain(format!("human input: {error}")))
    }

    /// Host-verified return of input control. It invalidates previous stamps;
    /// already-attempted Run input still needs independent reconciliation.
    pub fn reclaim_after_verification(
        &self,
        evidence: &str,
    ) -> Result<ControlStamp, DispatchError> {
        self.reclaim_observed(evidence, || Ok(()))
    }

    /// Native return checks run under the same input lock as generation change.
    /// Failure preserves human ownership and the old generation.
    pub(crate) fn reclaim_observed(
        &self,
        evidence: &str,
        observe: impl FnOnce() -> Result<(), DispatchError>,
    ) -> Result<ControlStamp, DispatchError> {
        require_evidence(evidence)?;
        let mut state = self.lock()?;
        if state.automatic {
            return Err(DispatchError::Blocked("input control is already automatic"));
        }
        let generation = state
            .stamp
            .generation
            .checked_add(1)
            .ok_or(DispatchError::Blocked("input control generation exhausted"))?;
        observe()?;
        state.stamp.generation = generation;
        state.automatic = true;
        Ok(state.stamp.clone())
    }

    /// The encoder must recheck the relevant native input state and use the
    /// production paste encoder. Only the committed Run input is supplied.
    /// No Enter is appended by this method.
    pub fn paste(
        &self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        stamp: &ControlStamp,
        readiness_evidence: &str,
        encode: impl FnOnce(&str) -> io::Result<Vec<u8>>,
    ) -> Result<InputPhase, DispatchError> {
        require_evidence(readiness_evidence)?;
        let mut state = self.lock_automatic(stamp)?;
        let event = NativeInputEvent::Begin {
            control: stamp.clone(),
            readiness_evidence: readiness_evidence.into(),
        };
        let (mut saved, bytes, directory) = if self.binding.location.host == ExecutionHost::Local {
            let guard = DirectoryStartGuard::for_input(store, target)?;
            self.check_target(&state, store, guard.manager(), target)?;
            let bytes = encode_initial(guard.manager(), target, encode)?;
            let directory = capture_directory(guard.manager(), target)?;
            let request = input_request(
                guard.manager(),
                target,
                event,
                generate_catalog_id("native-input-event"),
            );
            let saved = guard.commit_start(target, &directory, request)?;
            (saved, bytes, Some(directory))
        } else {
            let mut saved = store.locked(&target.manager_id)?;
            self.check_target(&state, store, &saved, target)?;
            let bytes = encode_initial(&saved, target, encode)?;
            record(&mut saved, target, event)?;
            (saved, bytes, None)
        };
        state.active = Some(target.clone());
        write_and_record(
            &mut state.writer,
            &mut saved,
            target,
            &bytes,
            NativeInputEvent::Written {
                control: stamp.clone(),
            },
            directory.as_ref(),
        )?;
        drop(saved);
        drop(state);
        Ok(InputPhase::Written)
    }

    /// A trusted observer must confirm this exact Run's input was consumed.
    /// This is not a model-facing way to assert readiness.
    pub fn confirm_consumed(
        &self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        stamp: &ControlStamp,
        evidence: &str,
    ) -> Result<(), DispatchError> {
        self.confirm_consumed_observed(store, target, stamp, evidence, || Ok(()))
    }

    /// Revalidate the owned native source after admission, while both the input
    /// and original Manager locks protect the new consumption record. This is
    /// a host-only prerequisite, not an editor-consumption evidence provider.
    pub(crate) fn confirm_consumed_observed(
        &self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        stamp: &ControlStamp,
        evidence: &str,
        observe: impl FnOnce() -> Result<(), DispatchError>,
    ) -> Result<(), DispatchError> {
        require_evidence(evidence)?;
        let state = self.lock_automatic(stamp)?;
        let mut saved = store.locked(&target.manager_id)?;
        self.check_target(&state, store, &saved, target)?;
        observe()?;
        record(
            &mut saved,
            target,
            NativeInputEvent::Consumed {
                control: stamp.clone(),
                evidence: evidence.into(),
            },
        )?;
        Ok(())
    }

    /// The encoder must recheck ordinary native input state and encode only the
    /// submission key. Persist Submitting before writing; never retry Enter here.
    pub fn submit(
        &self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        stamp: &ControlStamp,
        encode: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> Result<InputPhase, DispatchError> {
        self.submit_observed(store, target, stamp, encode, || {})
    }

    /// Private lifecycle notification; it runs only after Submitting is durable.
    pub(crate) fn submit_observed(
        &self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        stamp: &ControlStamp,
        encode: impl FnOnce() -> io::Result<Vec<u8>>,
        before_write: impl FnOnce(),
    ) -> Result<InputPhase, DispatchError> {
        let mut state = self.lock_automatic(stamp)?;
        let mut saved = store.locked(&target.manager_id)?;
        self.check_target(&state, store, &saved, target)?;
        let directory = if self.binding.location.host == ExecutionHost::Local {
            let directory = capture_directory(&saved, target)?;
            verify_existing(&saved, target, &directory)?;
            Some(directory)
        } else {
            None
        };
        let bytes = encode().map_err(DispatchError::Encoding)?;
        validate_bytes(&bytes)?;
        record(
            &mut saved,
            target,
            NativeInputEvent::BeginSubmit {
                control: stamp.clone(),
            },
        )?;
        state.active = Some(target.clone());
        before_write();
        write_and_record(
            &mut state.writer,
            &mut saved,
            target,
            &bytes,
            NativeInputEvent::Submitted {
                control: stamp.clone(),
            },
            directory.as_ref(),
        )?;
        drop(saved);
        drop(state);
        Ok(InputPhase::Submitted)
    }

    fn lock(&self) -> Result<MutexGuard<'_, InputState<W>>, DispatchError> {
        self.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => DispatchError::Busy,
            TryLockError::Poisoned(_) => DispatchError::Blocked("input controller is poisoned"),
        })
    }

    fn lock_automatic(
        &self,
        stamp: &ControlStamp,
    ) -> Result<MutexGuard<'_, InputState<W>>, DispatchError> {
        let state = self.lock()?;
        if !state.automatic || state.stamp != *stamp {
            return Err(DispatchError::Blocked(
                "automatic input control changed; reconcile first",
            ));
        }
        Ok(state)
    }

    fn check_target(
        &self,
        state: &InputState<W>,
        store: &FileManagerWorkspaces,
        saved: &LockedManagerWorkspace,
        target: &DispatchTarget,
    ) -> Result<(), DispatchError> {
        if let Some(owned) = &self.owned_provenance
            && owned.record_path != saved.record_path()
        {
            return Err(DispatchError::Blocked(
                "owned controller does not match the original Manager record path",
            ));
        }
        let manager = saved.snapshot();
        if manager.revision() != target.configuration_revision {
            return Err(DispatchError::Blocked(
                "Manager configuration changed; refresh authorization",
            ));
        }
        let run = current_run(saved, target)?;
        if run.location != self.binding.location || run.session != self.binding.session {
            return Err(DispatchError::Blocked(
                "writer is not bound to the Run's original location/session",
            ));
        }
        self.check_origin(run, target)?;
        crate::manager_worker_protocol::validate_saved(
            &target.manager_id,
            saved.record_path(),
            &target.run,
            run,
        )?;
        if let Some(active) = &state.active
            && (active.manager_id != target.manager_id || active.run.run_id != target.run.run_id)
        {
            let stopped = if active.manager_id == target.manager_id {
                manager
                    .ledger()
                    .runs()
                    .get(&active.run.run_id)
                    .is_some_and(|run| run.stopped_evidence.is_some())
            } else {
                store
                    .load(&active.manager_id)?
                    .ledger()
                    .runs()
                    .get(&active.run.run_id)
                    .is_some_and(|run| run.stopped_evidence.is_some())
            };
            if !stopped {
                return Err(DispatchError::Blocked(
                    "another Run still owns this session's input",
                ));
            }
        }
        Ok(())
    }

    fn check_origin(&self, run: &Run, target: &DispatchTarget) -> Result<(), DispatchError> {
        if run.retired_by.is_some() {
            return Err(DispatchError::Blocked(
                "retired Run never permits automatic input",
            ));
        }
        if let Some(owned) = &self.owned_provenance
            && (owned.manager_id != target.manager_id || owned.run != target.run)
        {
            return Err(DispatchError::Blocked(
                "owned controller does not match the original Manager/Run",
            ));
        }
        if run.origin == RunOrigin::OwnedFreshLocalClaude
            && (self.owned_provenance.is_none()
                || !run.native_launch_attempted
                || run.local_directory.is_none())
        {
            return Err(DispatchError::Blocked(
                "fresh owned Run requires its launched native controller",
            ));
        }
        Ok(())
    }
}

fn revoke<W>(state: &mut InputState<W>) -> Result<(), DispatchError> {
    if state.automatic {
        // A counter failure must not leave automatic input enabled.
        state.automatic = false;
        advance_generation(state)?;
    }
    Ok(())
}
fn advance_generation<W>(state: &mut InputState<W>) -> Result<(), DispatchError> {
    state.stamp.generation = state
        .stamp
        .generation
        .checked_add(1)
        .ok_or(DispatchError::Blocked("input control generation exhausted"))?;
    Ok(())
}
fn require_evidence(evidence: &str) -> Result<(), DispatchError> {
    if evidence.trim().is_empty() {
        Err(DispatchError::Blocked(
            "verified input evidence is required",
        ))
    } else {
        Ok(())
    }
}
fn validate_bytes(bytes: &[u8]) -> Result<(), DispatchError> {
    if bytes.is_empty() || bytes.len() > MAX_ENCODED_INPUT_BYTES {
        Err(DispatchError::Blocked(
            "encoded input is empty or exceeds 1 MiB",
        ))
    } else {
        Ok(())
    }
}
fn current_run<'a>(
    saved: &'a LockedManagerWorkspace,
    target: &DispatchTarget,
) -> Result<&'a Run, DispatchError> {
    let run = saved
        .snapshot()
        .ledger()
        .runs()
        .get(&target.run.run_id)
        .ok_or(DispatchError::Blocked("unknown Run"))?;
    if run.task_revision != target.run.task_revision
        || run.session.launch_id != target.run.launch_id
    {
        return Err(DispatchError::Blocked(
            "input does not match Run revision/launch identity",
        ));
    }
    Ok(run)
}
fn capture_directory(
    saved: &LockedManagerWorkspace,
    target: &DispatchTarget,
) -> Result<VerifiedLocalDirectory, DispatchError> {
    VerifiedLocalDirectory::capture(Path::new(&current_run(saved, target)?.location.directory))
        .map_err(DispatchError::Encoding)
}

fn encode_initial(
    saved: &LockedManagerWorkspace,
    target: &DispatchTarget,
    encode: impl FnOnce(&str) -> io::Result<Vec<u8>>,
) -> Result<Vec<u8>, DispatchError> {
    let run = current_run(saved, target)?;
    if run.input.len() > MAX_NATIVE_INPUT_BYTES {
        return Err(DispatchError::Blocked(
            "native input exceeds 16384 UTF-8 bytes",
        ));
    }
    let bytes = encode(&run.input).map_err(DispatchError::Encoding)?;
    validate_bytes(&bytes)?;
    Ok(bytes)
}

fn record(
    saved: &mut LockedManagerWorkspace,
    target: &DispatchTarget,
    event: NativeInputEvent,
) -> Result<(), ManagerStoreError> {
    record_with_id(
        saved,
        target,
        event,
        generate_catalog_id("native-input-event"),
    )
}

fn record_with_id(
    saved: &mut LockedManagerWorkspace,
    target: &DispatchTarget,
    event: NativeInputEvent,
    id: String,
) -> Result<(), ManagerStoreError> {
    let before = saved.snapshot().ledger().revision();
    let request = input_request(saved, target, event, id);
    let receipt = saved.transact(target.configuration_revision, request)?;
    // Even an unexpected internal ID collision must never turn a replay receipt
    // into fresh permission to write. Actual phase validation must have run.
    if saved.snapshot().ledger().revision() != before + 1 || receipt.revision != before + 1 {
        return Err(ManagerStoreError::Format(
            "native input event was replayed, not newly committed".into(),
        ));
    }
    Ok(())
}

fn input_request(
    saved: &LockedManagerWorkspace,
    target: &DispatchTarget,
    event: NativeInputEvent,
    id: String,
) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(id.clone()),
        operation_id: OperationId(id),
        expected_revision: saved.snapshot().ledger().revision(),
        rationale: "trusted native input observation".into(),
        changes: vec![Change::NativeInput {
            run: target.run.clone(),
            event,
        }],
    }
}

fn write_and_record(
    writer: &mut impl Write,
    saved: &mut LockedManagerWorkspace,
    target: &DispatchTarget,
    bytes: &[u8],
    success: NativeInputEvent,
    directory: Option<&VerifiedLocalDirectory>,
) -> Result<(), DispatchError> {
    let written = directory
        .map_or(Ok(()), VerifiedLocalDirectory::revalidate)
        .and_then(|()| writer.write_all(bytes))
        .and_then(|()| writer.flush());
    if let Err(error) = written {
        let reason =
            format!("directory check, write or flush failed; input may be uncertain: {error}");
        let persistence = record(
            saved,
            target,
            NativeInputEvent::Uncertain {
                reason: reason.clone(),
            },
        );
        return Err(DispatchError::Uncertain(match persistence {
            Ok(()) => reason,
            Err(error) => format!("{reason}; recording uncertainty also failed: {error}"),
        }));
    }
    record(saved, target, success).map_err(|error| {
        DispatchError::Uncertain(format!(
            "bytes were written but completion was not saved: {error}"
        ))
    })?;
    Ok(())
}

#[cfg(test)]
#[path = "manager_dispatcher_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manager_owned_dispatch_tests.rs"]
mod owned_tests;
