//! Owned, fresh local Claude PTYs connected to the Manager ledger and input
//! controller. Native manifests prove binding, not editor readiness or stopped
//! work. The evidence/encoder arguments remain trusted host ports (ADR-0119).
//! This module enables no autonomous UI scheduler and cannot attach by PID.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, ExecutionHost, OperationId, SessionSnapshot,
};
use muxdock_core::manager_dispatch::{ControlStamp, InputPhase};
use muxdock_core::project_catalog::{
    CatalogSource, ProjectCatalog, ProjectTargetSpec, generate_catalog_id,
};
use muxdock_core::project_view::AgentTool;
use muxdock_core::vt::screen::ModeState;
use sha2::{Digest, Sha256};

use crate::manager_claude_hooks::ClaudeHooks;
use crate::manager_directory_coordinator::DirectoryStartGuard;
use crate::manager_dispatcher::{ControlledInput, DispatchError, DispatchTarget, InputBinding};
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_receipts::NativeReceiptInbox;
use crate::manager_receipts::messages::{
    MessageCollection, MessageIntakeError, NativeMessageCollector,
};
#[cfg(all(test, windows))]
use crate::manager_receipts::read_receipt;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;
use crate::pty::{PtySize, SpawnConfig};
#[cfg(all(test, windows))]
use serde::Deserialize;

#[cfg(all(test, windows))]
use crate::manager_native_transport::OwnedPty;
use crate::manager_native_transport::{
    BindingGuard, OwnedNativeTransport, RawWriter, TerminalState, launch_path, screen_text,
    valid_uuid,
};

/// Allocate a new launch and explicit native ID before preparing the Run.
/// These are identities, not credentials. Never use --last/--continue to bind.
#[must_use]
pub fn fresh_claude_session() -> SessionSnapshot {
    use std::fmt::Write;
    let launch_id = generate_catalog_id("native-launch");
    let mut bytes: [u8; 32] = Sha256::digest(launch_id.as_bytes()).into();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in &bytes[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    SessionSnapshot {
        agent: Agent::ClaudeCode,
        launch_id,
        native_session_id: Some(format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeEditorState {
    Unverified,
}

#[derive(Debug, Clone)]
pub struct NativeSessionView {
    pub alive: bool,
    pub binding_verified: bool,
    /// Exact reason for pending/mismatched identity. This is never an input permit.
    pub binding_error: Option<String>,
    pub screen: String,
    pub screen_truncated: bool,
    pub editor: NativeEditorState,
    pub modes: ModeState,
    pub output_bytes: u64,
    pub reader_error: Option<String>,
    pub hook_error: Option<String>,
    pub activity_stop: crate::manager_activity::ActivityStopView,
}

struct LocalSpawnBinding {
    input: InputBinding,
    directory: VerifiedLocalDirectory,
    manager_record_path: PathBuf,
}

struct NativeWriter {
    raw: RawWriter,
    guard: BindingGuard,
    require_binding: Arc<AtomicBool>,
}
impl Write for NativeWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.require_binding.load(Ordering::Acquire) {
            self.guard.verify()?;
        } else if !self.guard.alive()? {
            return Err(io::Error::other("owned native child exited"));
        }
        self.raw
            .lock()
            .map_err(|_| io::Error::other("native writer poisoned"))?
            .write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.raw
            .lock()
            .map_err(|_| io::Error::other("native writer poisoned"))?
            .flush()
    }
}

/// Holds only a child created by this call, its sole input controller and its
/// inbox. Drop requests termination via that owned handle, never by numeric PID.
/// Reader drain and synchronous writes retain the ConPTY lifetime limitations.
pub struct LocalClaudeSession {
    // Preserve the previous Drop order: request owned-child termination before
    // releasing hooks/controllers that may still be observing the child.
    _transport: OwnedNativeTransport,
    guard: BindingGuard,
    input: ControlledInput<NativeWriter>,
    require_binding: Arc<AtomicBool>,
    terminal: Arc<Mutex<TerminalState>>,
    inbox: NativeReceiptInbox,
    messages: Mutex<NativeMessageCollector>,
    hooks: ClaudeHooks,
    target: DispatchTarget,
}

fn validate_launch_parameters(
    inbox_root: &Path,
    config_dir: &Path,
    size: PtySize,
) -> Result<(), DispatchError> {
    if !inbox_root.is_absolute() || !config_dir.is_absolute() {
        return Err(DispatchError::Blocked(
            "native session paths must be absolute",
        ));
    }
    if !(1..=240).contains(&size.cols) || !(1..=100).contains(&size.rows) {
        return Err(DispatchError::Blocked(
            "native session grid exceeds 240 by 100",
        ));
    }
    Ok(())
}

impl LocalClaudeSession {
    /// The Run must already contain a fresh explicit native UUID.
    ///
    /// Validates the current v2 project location, reserves its captured directory
    /// identity with the launch attempt, creates a no-clobber inbox, then spawns.
    /// Registry coordination ends after saving; the Manager lock stays held
    /// across spawn. Any failure requires reconciliation; calling this again
    /// cannot spawn another process, even after app restart.
    pub fn open(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &ProjectCatalog,
        inbox_root: &Path,
        size: PtySize,
    ) -> Result<Self, DispatchError> {
        let command = crate::launch::command_for_new_project_session(
            &AgentTool::ClaudeCode,
            None,
            true,
            true,
            None,
        );
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|p| p.join(".claude")))
            .ok_or(DispatchError::Blocked(
                "Claude config directory unavailable",
            ))?;
        Self::open_with_command(
            store,
            target,
            catalog,
            inbox_root,
            size,
            command,
            &config_dir,
        )
    }

    #[allow(clippy::too_many_arguments)] // Private transport seam for isolated process tests.
    fn open_with_command(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &ProjectCatalog,
        inbox_root: &Path,
        size: PtySize,
        command: SpawnConfig,
        config_dir: &Path,
    ) -> Result<Self, DispatchError> {
        Self::open_with_receipt_save(
            store,
            target,
            catalog,
            inbox_root,
            size,
            command,
            config_dir,
            |_| Ok(()),
        )
    }

    #[allow(clippy::too_many_arguments)] // Private pre-save fault seam; no production evidence port.
    #[allow(clippy::too_many_lines)] // Native launch keeps every scope and receipt barrier in one lock-scoped sequence.
    fn open_with_receipt_save(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &ProjectCatalog,
        inbox_root: &Path,
        size: PtySize,
        mut command: SpawnConfig,
        config_dir: &Path,
        before_receipt_save: impl FnOnce(&Path) -> Result<(), ManagerStoreError>,
    ) -> Result<Self, DispatchError> {
        validate_launch_parameters(inbox_root, config_dir, size)?;
        let saved = DirectoryStartGuard::acquire(store, &target.manager_id)?;
        if saved.snapshot().revision() != target.configuration_revision {
            return Err(DispatchError::Blocked(
                "Manager configuration changed before launch",
            ));
        }
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&target.run.run_id)
            .ok_or(DispatchError::Blocked("unknown native Run"))?
            .clone();
        if run.command.is_some()
            || run.session.agent != Agent::ClaudeCode
            || run.location.host != ExecutionHost::Local
            || run.session.launch_id != target.run.launch_id
            || run.task_revision != target.run.task_revision
        {
            return Err(DispatchError::Blocked(
                "only the original fresh local Claude Run can launch",
            ));
        }
        crate::manager_worker_protocol::validate_launch(
            &target.manager_id,
            saved.manager().record_path(),
            &target.run,
            &run,
            inbox_root,
        )?;
        let native_id = run
            .session
            .native_session_id
            .clone()
            .filter(|id| valid_uuid(id))
            .ok_or(DispatchError::Blocked(
                "fresh explicit Claude UUID required",
            ))?;
        let verified_directory =
            VerifiedLocalDirectory::capture(Path::new(&run.location.directory))
                .map_err(DispatchError::Encoding)?;
        let directory = PathBuf::from(&verified_directory.identity().canonical_at_claim);
        let task = &saved.snapshot().ledger().tasks()[&run.task_id];
        let project = catalog
            .projects
            .iter()
            .find(|p| p.id == task.project_id)
            .ok_or(DispatchError::Blocked("native project is unavailable"))?;
        if catalog.source != CatalogSource::V2
            || project.target != ProjectTargetSpec::Local
            || !Path::new(&project.path).is_absolute()
            || fs::canonicalize(&project.path).map_err(DispatchError::Encoding)? != directory
        {
            return Err(DispatchError::Blocked(
                "prepared location no longer matches current local project",
            ));
        }
        command.cwd = Some(launch_path(&directory));
        let before = saved.snapshot().ledger().revision();
        let event = generate_catalog_id("native-launch-attempt");
        let (mut saved, pending) = saved.commit_registered_launch(
            target,
            &verified_directory,
            inbox_root,
            DecisionRequest {
                source_event: EventId(event.clone()),
                operation_id: OperationId(event),
                expected_revision: before,
                rationale: "host is about to create an owned native PTY".into(),
                changes: vec![Change::BeginNativeLaunch {
                    run: target.run.clone(),
                }],
            },
        )?;
        if saved.snapshot().ledger().revision() != before + 1 {
            return Err(DispatchError::Blocked(
                "replayed launch is not spawn authorization",
            ));
        }
        let inbox = pending.create_and_commit(&mut saved, before_receipt_save)?;
        let hooks = launch_hooks(&mut command, target, &run, &inbox)?;
        command.args.extend(["--session-id".into(), native_id]);
        let session = Self::spawn_owned(
            &command,
            size,
            config_dir,
            LocalSpawnBinding {
                input: InputBinding {
                    location: run.location,
                    session: run.session,
                },
                directory: verified_directory,
                manager_record_path: saved.record_path().to_path_buf(),
            },
            target,
            inbox,
            hooks,
        );
        drop(saved);
        session
    }

    fn spawn_owned(
        command: &SpawnConfig,
        size: PtySize,
        config_dir: &Path,
        binding: LocalSpawnBinding,
        target: &DispatchTarget,
        inbox: NativeReceiptInbox,
        hooks: ClaudeHooks,
    ) -> Result<Self, DispatchError> {
        let native_id = binding
            .input
            .session
            .native_session_id
            .clone()
            .ok_or(DispatchError::Blocked("native ID missing"))?;
        let transport =
            OwnedNativeTransport::spawn(command, size, config_dir, native_id, &binding.directory)?;
        let guard = transport.guard.clone();
        let terminal = Arc::clone(&transport.terminal);
        let require_binding = Arc::new(AtomicBool::new(true));
        Ok(Self {
            input: ControlledInput::new_owned(
                binding.input,
                NativeWriter {
                    raw: Arc::clone(&transport.raw),
                    guard: guard.clone(),
                    require_binding: Arc::clone(&require_binding),
                },
                target,
                &binding.manager_record_path,
            ),
            guard,
            require_binding,
            terminal,
            messages: Mutex::new(inbox.message_collector()),
            inbox,
            hooks,
            target: target.clone(),
            _transport: transport,
        })
    }

    pub fn inspect(&self) -> Result<NativeSessionView, DispatchError> {
        let alive = self.guard.alive().map_err(DispatchError::Encoding)?;
        let binding_error = self.guard.verify().err().map(|e| e.to_string());
        let hook_error = self.hooks.error();
        let control = self.input.automatic_stamp().ok();
        let activity_stop =
            self.hooks
                .activity_stop(control.as_ref(), alive, binding_error.is_none());
        let state = self
            .terminal
            .lock()
            .map_err(|_| DispatchError::Blocked("native terminal poisoned"))?;
        let screen = state
            .screen
            .lock()
            .map_err(|_| DispatchError::Blocked("native terminal screen poisoned"))?;
        let (text, screen_truncated) = screen_text(&screen);
        Ok(NativeSessionView {
            alive,
            binding_verified: binding_error.is_none(),
            binding_error,
            screen: text,
            screen_truncated,
            editor: NativeEditorState::Unverified,
            modes: *screen.modes(),
            output_bytes: state.output_bytes,
            reader_error: state.reader_error.clone(),
            hook_error,
            activity_stop,
        })
    }

    #[must_use]
    pub fn inbox(&self) -> &NativeReceiptInbox {
        &self.inbox
    }
    pub fn automatic_stamp(&self) -> Result<ControlStamp, DispatchError> {
        self.input.automatic_stamp()
    }

    /// Collect original-Run messages independently of input ownership and native
    /// observations. Concurrent collection reports Busy without taking the writer
    /// or presenting an unverified source cursor as recovered progress.
    pub fn collect_messages(
        &self,
        store: &FileManagerWorkspaces,
    ) -> Result<MessageCollection, MessageIntakeError> {
        let mut collector = self
            .messages
            .try_lock()
            .map_err(|error| MessageIntakeError {
                progress: MessageCollection::default(),
                cause: match error {
                    TryLockError::WouldBlock => ManagerStoreError::Busy,
                    TryLockError::Poisoned(_) => {
                        ManagerStoreError::Format("native message collector poisoned".into())
                    }
                },
            })?;
        collector.collect(store)
    }

    /// Queue already committed original-Run receipts for Manager processing.
    /// This reads the journal without requiring live child/editor ownership.
    pub fn collect_receipt_notifications(
        &self,
        store: &FileManagerWorkspaces,
    ) -> Result<
        crate::manager_receipts::notifications::NotificationCollection,
        crate::manager_receipts::notifications::NotificationError,
    > {
        crate::manager_receipts::notifications::collect(
            store,
            &self.target.manager_id,
            &self.target.run,
        )
    }

    /// Persist exact post-submit/Stop hook observations, never input permits.
    /// Collect the independent original-Run inbox even if this observer fails.
    pub fn collect_observations(
        &self,
        store: &FileManagerWorkspaces,
    ) -> Result<usize, DispatchError> {
        let stamp = self.input.automatic_stamp()?;
        self.hooks
            .collect(store, &stamp, || self.verified_modes().map(|_| ()))
    }

    /// Trusted observer port only. Binding/idle/elapsed time alone is insufficient
    /// readiness evidence. No model-facing operation exposes this method.
    pub fn paste(
        &self,
        store: &FileManagerWorkspaces,
        stamp: &ControlStamp,
        evidence: &str,
        encode: impl FnOnce(&str, ModeState) -> io::Result<Vec<u8>>,
    ) -> Result<InputPhase, DispatchError> {
        self.input
            .paste(store, &self.target, stamp, evidence, |text| {
                // The dispatcher holds the input and original Manager locks
                // before invoking this encoder. Never reuse a pre-lock mode read.
                let modes = self.verified_modes().map_err(io::Error::other)?;
                encode(text, modes)
            })
    }
    pub fn confirm_consumed(
        &self,
        store: &FileManagerWorkspaces,
        stamp: &ControlStamp,
        evidence: &str,
    ) -> Result<(), DispatchError> {
        self.input
            .confirm_consumed_observed(store, &self.target, stamp, evidence, || {
                self.verified_modes().map(|_| ())
            })
    }
    pub fn submit(
        &self,
        store: &FileManagerWorkspaces,
        stamp: &ControlStamp,
        encode: impl FnOnce(ModeState) -> io::Result<Vec<u8>>,
    ) -> Result<InputPhase, DispatchError> {
        self.input.submit_observed(
            store,
            &self.target,
            stamp,
            || {
                let modes = self.verified_modes().map_err(io::Error::other)?;
                encode(modes)
            },
            || self.hooks.arm(stamp),
        )
    }
    fn verified_modes(&self) -> Result<ModeState, DispatchError> {
        self.guard.verify().map_err(DispatchError::Encoding)?;
        let state = self
            .terminal
            .lock()
            .map_err(|_| DispatchError::Blocked("native terminal poisoned"))?;
        if state.reader_error.is_some() {
            return Err(DispatchError::Blocked("native output observer failed"));
        }
        let screen = state
            .screen
            .lock()
            .map_err(|_| DispatchError::Blocked("native terminal screen poisoned"))?;
        let modes = *screen.modes();
        drop(screen);
        drop(state);
        Ok(modes)
    }
    /// Allows a human to handle an initial trust menu on this owned child. Busy
    /// is not takeover: the caller must queue it. No direct writer escapes.
    pub fn write_human(&mut self, bytes: &[u8]) -> Result<(), DispatchError> {
        self.input.take_over()?;
        self.hooks.revoke();
        self.require_binding.store(false, Ordering::Release);
        self.input.write_human(bytes)
    }
    pub fn reclaim_after_verification(
        &mut self,
        evidence: &str,
    ) -> Result<ControlStamp, DispatchError> {
        self.input.reclaim_observed(evidence, || {
            self.verified_modes()?;
            self.require_binding.store(true, Ordering::Release);
            Ok(())
        })
    }
}

fn launch_hooks(
    command: &mut SpawnConfig,
    target: &DispatchTarget,
    run: &muxdock_core::manager::Run,
    inbox: &NativeReceiptInbox,
) -> Result<ClaudeHooks, DispatchError> {
    let hooks = ClaudeHooks::start(
        InputBinding {
            location: run.location.clone(),
            session: run.session.clone(),
        },
        target,
        inbox.directory(),
    )
    .map_err(DispatchError::Encoding)?;
    // Per-launch settings merge with existing settings. Keep callback
    // credentials out of command arguments and terminal parse diagnostics.
    let hook_settings = inbox.directory().join("native-hooks.json");
    let settings: serde_json::Value = serde_json::from_str(hooks.settings())
        .map_err(io::Error::other)
        .map_err(DispatchError::Encoding)?;
    crate::manager_store::write_document(&hook_settings, &settings, true)?;
    command.args.extend([
        "--settings".into(),
        launch_path(&hook_settings).to_string_lossy().into(),
    ]);
    Ok(hooks)
}

#[cfg(test)]
#[path = "manager_native_session_tests.rs"]
mod tests;
