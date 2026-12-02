//! First owned local Claude runtime for the Manager itself. It is independent
//! of every Worker Task/Run and exposes no prompt, paste, submit or wake port.
//! Output mounting transfers the original parser; resizing retains child ownership.
//! Binding and direct-child exit are observations, never execution acceptance
//! or a guarantee that all activity has stopped.

use std::path::{Path, PathBuf};

use muxdock_core::manager::{Agent, Change, DecisionRequest, EventId, OperationId};
use muxdock_core::manager_session::{ManagerSessionId, ManagerSessionLaunch, ManagerSessionRef};
use muxdock_core::manager_workspace::ManagerId;
use muxdock_core::project_catalog::generate_catalog_id;
use muxdock_core::project_view::AgentTool;
use muxdock_core::vt::screen::ModeState;

use crate::manager_directory_coordinator::DirectoryStartGuard;
use crate::manager_dispatcher::DispatchError;
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_native_session::{NativeEditorState, fresh_claude_session};
use crate::manager_native_transport::{OwnedNativeTransport, launch_path, screen_text};
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};
use crate::pty::{PtySize, SpawnConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerSessionTarget {
    pub manager_id: ManagerId,
    pub configuration_revision: u64,
    pub expected_ledger_revision: u64,
}

#[derive(Debug, Clone)]
pub struct ManagerSessionView {
    pub manager_id: ManagerId,
    pub session: ManagerSessionRef,
    pub pid: u32,
    pub alive: bool,
    pub binding_verified: bool,
    pub binding_error: Option<String>,
    pub observations: ManagerSessionObservations,
    pub editor: NativeEditorState,
    pub screen: String,
    pub screen_truncated: bool,
    pub modes: ModeState,
    pub output_bytes: u64,
    pub reader_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagerSessionObservations {
    pub binding_recorded: bool,
    pub exit_recorded: bool,
}

/// Only this runtime constructs the token after observing its owned child.
/// The store validates the original record path and the one allowed typed fact.
pub(crate) struct OwnedManagerSessionObservation {
    record_path: PathBuf,
    manager_id: ManagerId,
    request: DecisionRequest,
}

impl OwnedManagerSessionObservation {
    pub(crate) fn into_parts(self) -> (PathBuf, ManagerId, DecisionRequest) {
        (self.record_path, self.manager_id, self.request)
    }
}

#[derive(Clone, Copy)]
enum Observation {
    Child,
    Binding,
    Exit,
}

/// Owns exactly the child created by this object. Drop requests termination
/// through that held handle while retaining the durable attempt and claim.
pub struct LocalManagerClaude {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    session: ManagerSessionRef,
    record_path: PathBuf,
    transport: OwnedNativeTransport,
}

impl LocalManagerClaude {
    /// First launch only. A prior attempt, even without a child/binding receipt,
    /// cannot be retried by opening again. No existing session is attached.
    pub fn open(
        store: &FileManagerWorkspaces,
        target: &ManagerSessionTarget,
        host_mcp_executable: &Path,
        size: PtySize,
    ) -> Result<Self, DispatchError> {
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|path| path.join(".claude")))
            .ok_or(DispatchError::Blocked(
                "Claude config directory unavailable",
            ))?;
        Self::open_with_command_factory(
            store,
            target,
            size,
            &config_dir,
            |session, registry, data_directory| {
                let mut command = crate::launch::command_for_new_project_session(
                    &AgentTool::ClaudeCode,
                    None,
                    true,
                    true,
                    None,
                );
                crate::manager_session_mcp::configure_in(
                    &mut command,
                    registry,
                    data_directory,
                    &target.manager_id,
                    session,
                    host_mcp_executable,
                )?;
                command
                    .args
                    .extend(["--session-id".into(), session.native_session_id.clone()]);
                Ok(command)
            },
        )
    }

    fn open_with_command_factory(
        store: &FileManagerWorkspaces,
        target: &ManagerSessionTarget,
        size: PtySize,
        config_dir: &Path,
        command: impl FnOnce(&ManagerSessionRef, &Path, &Path) -> Result<SpawnConfig, DispatchError>,
    ) -> Result<Self, DispatchError> {
        Self::open_with_after_spawn(store, target, size, config_dir, command, |_| Ok(()))
    }

    // Private deterministic fault seam. The public production path always uses
    // the no-op above; no arbitrary command, writer or observation token escapes.
    fn open_with_after_spawn(
        store: &FileManagerWorkspaces,
        target: &ManagerSessionTarget,
        size: PtySize,
        config_dir: &Path,
        command: impl FnOnce(&ManagerSessionRef, &Path, &Path) -> Result<SpawnConfig, DispatchError>,
        after_spawn: impl FnOnce(&Self) -> Result<(), DispatchError>,
    ) -> Result<Self, DispatchError> {
        if !config_dir.is_absolute()
            || !(1..=240).contains(&size.cols)
            || !(1..=100).contains(&size.rows)
        {
            return Err(DispatchError::Blocked(
                "invalid native Manager paths or grid",
            ));
        }
        let start = DirectoryStartGuard::acquire(store, &target.manager_id)?;
        if start.snapshot().revision() != target.configuration_revision
            || start.snapshot().ledger().revision() != target.expected_ledger_revision
            || start.snapshot().settings().agent != Agent::ClaudeCode
            || start.snapshot().ledger().manager_session().is_some()
        {
            return Err(DispatchError::Blocked(
                "Manager scope changed or already attempted native launch",
            ));
        }
        let workspace = start.snapshot().settings().workspace.clone();
        let directory =
            VerifiedLocalDirectory::capture(&workspace).map_err(DispatchError::Encoding)?;
        let fresh = fresh_claude_session();
        let session = ManagerSessionRef {
            session_id: ManagerSessionId(generate_catalog_id("manager-session")),
            launch_id: fresh.launch_id,
            native_session_id: fresh
                .native_session_id
                .ok_or(DispatchError::Blocked("fresh Manager UUID missing"))?,
            control_generation: 0,
        };
        let source = EventId(format!("manager-session:{}:attempt", session.session_id.0));
        let mut locked = start.commit_manager_start(
            &directory,
            DecisionRequest {
                operation_id: OperationId(source.0.clone()),
                source_event: source,
                expected_revision: target.expected_ledger_revision,
                rationale: "host is about to create its first owned native Manager child".into(),
                changes: vec![Change::BeginManagerSession {
                    launch: ManagerSessionLaunch {
                        session: session.clone(),
                        agent: Agent::ClaudeCode,
                        workspace,
                        directory: directory.identity().clone(),
                    },
                }],
            },
        )?;
        let record_path = locked.record_path().to_path_buf();
        let registry = locked.registry_root();
        let data_directory = record_path
            .parent()
            .ok_or(DispatchError::Blocked("Manager record has no parent"))?;
        let mut command = command(&session, registry, data_directory)?;
        command.cwd = Some(launch_path(Path::new(
            &directory.identity().canonical_at_claim,
        )));
        let transport = OwnedNativeTransport::spawn(
            &command,
            size,
            config_dir,
            session.native_session_id.clone(),
            &directory,
        )?;
        let owned = Self {
            store: FileManagerWorkspaces::at(registry),
            manager_id: target.manager_id.clone(),
            session,
            record_path,
            transport,
        };
        after_spawn(&owned)?;
        owned.record(&mut locked, Observation::Child)?;
        drop(locked);
        Ok(owned)
    }

    /// Inspect and persist only original-child facts while holding the original
    /// Manager lock. Later profile changes do not discard an independent receipt.
    pub fn inspect(&self) -> Result<ManagerSessionView, DispatchError> {
        let mut locked = self.store.locked(&self.manager_id)?;
        self.check_scope(&locked)?;
        let alive = self
            .transport
            .guard
            .alive()
            .map_err(DispatchError::Encoding)?;
        let binding_error = self
            .transport
            .guard
            .verify()
            .err()
            .map(|error| error.to_string());
        let saved = locked
            .snapshot()
            .ledger()
            .manager_session()
            .ok_or(DispatchError::Blocked("owned Manager session disappeared"))?;
        if alive && binding_error.is_none() && !saved.binding_observed && !saved.exit_observed {
            self.record(&mut locked, Observation::Binding)?;
        }
        let alive = alive
            && self
                .transport
                .guard
                .alive()
                .map_err(DispatchError::Encoding)?;
        let saved = locked
            .snapshot()
            .ledger()
            .manager_session()
            .ok_or(DispatchError::Blocked("owned Manager session disappeared"))?;
        if !alive && !saved.exit_observed {
            self.record(&mut locked, Observation::Exit)?;
        }
        let saved = locked
            .snapshot()
            .ledger()
            .manager_session()
            .ok_or(DispatchError::Blocked("owned Manager session disappeared"))?;
        let terminal = self
            .transport
            .terminal
            .lock()
            .map_err(|_| DispatchError::Blocked("native Manager terminal poisoned"))?;
        let screen = terminal
            .screen
            .lock()
            .map_err(|_| DispatchError::Blocked("native terminal screen poisoned"))?;
        let (text, screen_truncated) = screen_text(&screen);
        Ok(ManagerSessionView {
            manager_id: self.manager_id.clone(),
            session: self.session.clone(),
            pid: self.transport.guard.pid,
            alive,
            binding_verified: alive && binding_error.is_none(),
            binding_error,
            observations: ManagerSessionObservations {
                binding_recorded: saved.binding_observed,
                exit_recorded: saved.exit_observed,
            },
            editor: NativeEditorState::Unverified,
            screen: text,
            screen_truncated,
            modes: *screen.modes(),
            output_bytes: terminal.output_bytes,
            reader_error: terminal.reader_error.clone(),
        })
    }

    /// Transfer the existing output parser once to the host renderer. This is
    /// a worker-thread operation. The factory must not call back into this
    /// session: the original Manager and terminal locks span the transfer.
    /// It receives no writer, controller, child handle or native input permit.
    pub fn mount_terminal<T: crate::manager_native_terminal::NativeTerminalOutput + 'static>(
        &self,
        factory: impl FnOnce(
            muxdock_core::vt::VtParser<muxdock_core::vt::shared_screen::SharedScreen>,
        ) -> std::sync::Arc<T>,
    ) -> Result<std::sync::Arc<T>, DispatchError> {
        let locked = self.store.locked(&self.manager_id)?;
        self.check_scope(&locked)?;
        if !self
            .transport
            .guard
            .alive()
            .map_err(DispatchError::Encoding)?
        {
            return Err(DispatchError::Blocked(
                "owned Manager child exited before terminal mount",
            ));
        }
        let runtime = self
            .transport
            .terminal
            .lock()
            .map_err(|_| DispatchError::Blocked("native Manager terminal poisoned"))?
            .mount(factory)?;
        drop(locked);
        Ok(runtime)
    }

    /// Resize only this held child's output terminal. Every explicit request
    /// reaches the PTY, including a same-size request after an earlier failure.
    /// The bool describes screen geometry change, not editor or stop evidence.
    pub fn resize_terminal(&self, size: PtySize) -> Result<bool, DispatchError> {
        if !(1..=240).contains(&size.cols) || !(1..=100).contains(&size.rows) {
            return Err(DispatchError::Blocked(
                "native Manager grid exceeds 240 by 100",
            ));
        }
        let locked = self.store.locked(&self.manager_id)?;
        self.check_scope(&locked)?;
        if !self
            .transport
            .guard
            .alive()
            .map_err(DispatchError::Encoding)?
        {
            return Err(DispatchError::Blocked(
                "owned Manager child exited before resize",
            ));
        }
        let terminal = self
            .transport
            .terminal
            .lock()
            .map_err(|_| DispatchError::Blocked("native Manager terminal poisoned"))?;
        if terminal.reader_error.is_some() {
            return Err(DispatchError::Blocked(
                "native Manager output observer failed",
            ));
        }
        let changed = terminal
            .resize(
                muxdock_core::vt::ScreenSize {
                    cols: size.cols,
                    rows: size.rows,
                },
                &mut || {
                    self.transport
                        .guard
                        .pty
                        .lock()
                        .map_err(|_| std::io::Error::other("owned Manager PTY poisoned"))?
                        .resize(size)
                        .map_err(std::io::Error::other)
                },
            )
            .map_err(DispatchError::Encoding)?;
        drop(terminal);
        drop(locked);
        Ok(changed)
    }

    fn check_scope(&self, locked: &LockedManagerWorkspace) -> Result<(), DispatchError> {
        let original = locked
            .snapshot()
            .ledger()
            .manager_session()
            .ok_or(DispatchError::Blocked("owned Manager session disappeared"))?;
        if locked.record_path() != self.record_path
            || locked.snapshot().id() != &self.manager_id
            || original.launch.session != self.session
            || original
                .child_pid
                .is_some_and(|pid| pid != self.transport.guard.pid)
        {
            return Err(DispatchError::Blocked(
                "owned Manager observation scope changed",
            ));
        }
        Ok(())
    }

    fn record(
        &self,
        locked: &mut LockedManagerWorkspace,
        observation: Observation,
    ) -> Result<(), DispatchError> {
        self.check_scope(locked)?;
        let pid = self.transport.guard.pid;
        let session = self.session.clone();
        let (suffix, change) = match observation {
            Observation::Child => ("child", Change::RecordManagerSessionChild { session, pid }),
            Observation::Binding => (
                "binding",
                Change::ObserveManagerSessionBinding { session, pid },
            ),
            Observation::Exit => ("exit", Change::ObserveManagerSessionExit { session, pid }),
        };
        let source = EventId(format!(
            "manager-session:{}:{suffix}",
            self.session.session_id.0
        ));
        let token = OwnedManagerSessionObservation {
            record_path: self.record_path.clone(),
            manager_id: self.manager_id.clone(),
            request: DecisionRequest {
                operation_id: OperationId(source.0.clone()),
                source_event: source,
                expected_revision: locked.snapshot().ledger().revision(),
                rationale: "fact observed through the original owned Manager child handle".into(),
                changes: vec![change],
            },
        };
        locked.transact_manager_session_observation(locked.snapshot().revision(), token)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "manager_native_manager_tests.rs"]
mod tests;
