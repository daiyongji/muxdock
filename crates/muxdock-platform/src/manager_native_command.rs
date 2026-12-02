//! Owned native CLI request execution. No TUI readiness/consumption or stop permits.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::manager_directory_coordinator::DirectoryStartGuard;
use crate::manager_dispatcher::{DispatchError, DispatchTarget};
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_receipts::{NativeReceipt, NativeReceiptInbox, ReceiptPayload};
use crate::manager_setup::VerifiedProjectCatalog;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};
use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId, Run, RunOrigin};
use muxdock_core::manager_command::NativeCommandEvent;
use muxdock_core::manager_workspace::ManagerId;
use muxdock_core::project_catalog::generate_catalog_id;

#[path = "manager_command_output.rs"]
mod output;
#[path = "manager_command_pipe.rs"]
mod pipe;
#[path = "manager_command_program.rs"]
mod program;

#[path = "manager_interactive.rs"]
pub mod interactive;

const RUN_DEADLINE: Duration = Duration::from_mins(30);

/// Output sink used when the desktop MuxDock mounts this command in a terminal session.
pub type CommandOutputSink = Arc<dyn Fn(&[u8]) + Send + Sync + 'static>;

pub(crate) struct OwnedCommandObservation {
    record: PathBuf,
    manager: ManagerId,
    request: DecisionRequest,
}
impl OwnedCommandObservation {
    pub(crate) fn into_parts(self) -> (PathBuf, ManagerId, DecisionRequest) {
        (self.record, self.manager, self.request)
    }
}

struct Scope {
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    record: PathBuf,
    run: Run,
    directory: Arc<VerifiedLocalDirectory>,
    inbox: NativeReceiptInbox,
}
impl Scope {
    fn record_locked(
        &self,
        saved: &mut LockedManagerWorkspace,
        event: NativeCommandEvent,
    ) -> Result<(), ManagerStoreError> {
        if saved.record_path() != self.record {
            return Err(ManagerStoreError::Format(
                "native command original record changed".into(),
            ));
        }
        let original = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&self.target.run.run_id)
            .ok_or_else(|| ManagerStoreError::Format("native command Run missing".into()))?;
        crate::manager_worker_protocol::validate_saved(
            &self.target.manager_id,
            &self.record,
            &self.target.run,
            original,
        )?;
        let before = saved.snapshot().ledger().revision();
        let id = generate_catalog_id("command-observation");
        let result = saved.transact_native_command(OwnedCommandObservation {
            record: self.record.clone(),
            manager: self.target.manager_id.clone(),
            request: DecisionRequest {
                source_event: EventId(id.clone()),
                operation_id: OperationId(id),
                expected_revision: before,
                rationale: "owned native command protocol observation; no TUI or cessation permit"
                    .into(),
                changes: vec![Change::NativeCommand {
                    run: self.target.run.clone(),
                    event,
                }],
            },
        })?;
        if result.revision != before + 1 {
            return Err(ManagerStoreError::Format(
                "command observation was not newly saved".into(),
            ));
        }
        Ok(())
    }
    fn record(&self, event: NativeCommandEvent) -> Result<(), ManagerStoreError> {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match self.store.locked(&self.target.manager_id) {
                Ok(mut saved) => return self.record_locked(&mut saved, event),
                Err(ManagerStoreError::Busy) if Instant::now() < until => {
                    thread::sleep(Duration::from_millis(30));
                }
                Err(error) => return Err(error),
            }
        }
    }
    fn publish(&self, sequence: u32, payload: ReceiptPayload) -> Result<(), ManagerStoreError> {
        let receipt = NativeReceipt {
            version: 1,
            manager_id: self.target.manager_id.clone(),
            task_id: self.run.task_id.clone(),
            run: self.target.run.clone(),
            event_id: format!("native-command-{}-{sequence}", self.target.run.launch_id),
            sequence,
            payload,
        };
        self.inbox.publish_command_receipt(&self.store, &receipt)?;
        self.inbox.collect(&self.store)?;
        let _ = crate::manager_receipts::notifications::collect(
            &self.store,
            &self.target.manager_id,
            &self.target.run,
        );
        Ok(())
    }
    fn failed(&self, reason: &str) {
        let _ = self.record(NativeCommandEvent::Failed {
            reason: output::clip(reason, 4096),
        });
    }
}

/// Holds the actual child handle, never a reconstructed PID. Dropping this owner
/// ends only this held child and does not declare that its external work stopped.
pub struct NativeCommandRuntime {
    child: Arc<Mutex<Child>>,
    finished: Arc<AtomicBool>,
}
impl NativeCommandRuntime {
    pub fn launch(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &VerifiedProjectCatalog,
    ) -> Result<Self, DispatchError> {
        let saved = store.load(&target.manager_id)?;
        let run = saved
            .ledger()
            .runs()
            .get(&target.run.run_id)
            .ok_or(DispatchError::Blocked("command Run unavailable"))?;
        let result = program::command(run).and_then(|command| {
            Self::launch_with_command(store, target, catalog, command, RUN_DEADLINE, None)
        });
        if let Err(error) = &result {
            record_not_started(store, target, &error.to_string());
        }
        result
    }
    /// Launch the owned command from the desktop process while forwarding its
    /// output into a MuxDock TerminalRuntime. The child remains owned here;
    /// the web process never receives the handle.
    pub fn launch_terminal(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &VerifiedProjectCatalog,
        output: CommandOutputSink,
    ) -> Result<Self, DispatchError> {
        let saved = store.load(&target.manager_id)?;
        let run = saved
            .ledger()
            .runs()
            .get(&target.run.run_id)
            .ok_or(DispatchError::Blocked("command Run unavailable"))?;
        let result = program::command(run).and_then(|command| {
            Self::launch_with_command(store, target, catalog, command, RUN_DEADLINE, Some(output))
        });
        if let Err(error) = &result {
            record_not_started(store, target, &error.to_string());
        }
        result
    }
    #[allow(clippy::too_many_lines)] // The lock, receipt barrier, child ownership and pipe setup are one admission sequence.
    fn launch_with_command(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &VerifiedProjectCatalog,
        mut command: Command,
        deadline: Duration,
        output: Option<CommandOutputSink>,
    ) -> Result<Self, DispatchError> {
        let (scope, mut saved) = admit_launch(store, target, catalog, 2)?;
        let stdout = scope.inbox.create_command_file("native-stdout.jsonl")?;
        let stderr = scope.inbox.create_command_file("native-stderr.log")?;
        let mut details = scope.inbox.create_command_file("native-command.json")?;
        let metadata = serde_json::json!({"run":target.run,"program":command.get_program().to_string_lossy(),"arguments":command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>(),"directory":scope.run.location.directory});
        serde_json::to_writer(&mut details, &metadata)
            .map_err(|error| DispatchError::Encoding(io::Error::other(error)))?;
        details.flush().map_err(DispatchError::Encoding)?;
        scope
            .directory
            .revalidate()
            .map_err(DispatchError::Encoding)?;
        catalog
            .revalidate()
            .map_err(|_| DispatchError::Blocked("command catalog changed before spawn"))?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::proc_kill::configure_background_command(&mut command);
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = scope.record_locked(
                    &mut saved,
                    NativeCommandEvent::Failed {
                        reason: format!("native spawn failed: {error}"),
                    },
                );
                return Err(DispatchError::Encoding(error));
            }
        };
        let child = Arc::new(Mutex::new(child));
        let finished = Arc::new(AtomicBool::new(false));
        let runtime = Self {
            child: Arc::clone(&child),
            finished: Arc::clone(&finished),
        };
        let pid = child
            .lock()
            .map_err(|_| DispatchError::Blocked("command child lock poisoned"))?
            .id();
        if let Err(error) =
            scope.record_locked(&mut saved, NativeCommandEvent::ChildSpawned { pid })
        {
            kill_held(&child);
            return Err(DispatchError::Encoding(io::Error::other(error.to_string())));
        }
        drop(saved);
        thread::Builder::new()
            .name("manager-native-command".into())
            .spawn(move || {
                execute(scope, child, stdout, stderr, deadline, output);
                finished.store(true, Ordering::Release);
            })
            .map_err(DispatchError::Encoding)?;
        Ok(runtime)
    }
    #[cfg(test)]
    pub(crate) fn launch_fixture(
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &VerifiedProjectCatalog,
        command: Command,
        deadline: Duration,
    ) -> Result<Self, DispatchError> {
        Self::launch_with_command(store, target, catalog, command, deadline, None)
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
}

/// Shared original-Run registration barrier for native stdio and PTY launches.
fn admit_launch(
    store: &FileManagerWorkspaces,
    target: &DispatchTarget,
    catalog: &VerifiedProjectCatalog,
    protocol_version: u32,
) -> Result<(Arc<Scope>, LockedManagerWorkspace), DispatchError> {
    let guard = DirectoryStartGuard::acquire(store, &target.manager_id)?;
    if guard.snapshot().revision() != target.configuration_revision {
        return Err(DispatchError::Blocked("command configuration changed"));
    }
    let run = guard
        .snapshot()
        .ledger()
        .runs()
        .get(&target.run.run_id)
        .ok_or(DispatchError::Blocked("command Run missing"))?
        .clone();
    if run.origin != RunOrigin::OwnedFreshLocalCommand
        || run.command.is_none()
        || run.task_revision != target.run.task_revision
        || run.session.launch_id != target.run.launch_id
        || run
            .worker_protocol
            .as_ref()
            .is_none_or(|protocol| protocol.version != protocol_version)
    {
        return Err(DispatchError::Blocked(
            "only an original Run with the matching transport may launch",
        ));
    }
    catalog
        .revalidate()
        .map_err(|_| DispatchError::Blocked("command project catalog changed"))?;
    let task = &guard.snapshot().ledger().tasks()[&run.task_id];
    let project = guard
        .snapshot()
        .resolve_project(&task.project_id, catalog.catalog())
        .map_err(ManagerStoreError::from)?;
    let directory = Arc::new(
        VerifiedLocalDirectory::capture(Path::new(&project.path))
            .map_err(DispatchError::Encoding)?,
    );
    if Path::new(&directory.identity().canonical_at_claim) != Path::new(&run.location.directory) {
        return Err(DispatchError::Blocked("command project location changed"));
    }
    let root = PathBuf::from(
        &run.worker_protocol
            .as_ref()
            .ok_or(DispatchError::Blocked("command packet missing"))?
            .receipt_root,
    );
    crate::manager_worker_protocol::validate_launch(
        &target.manager_id,
        guard.manager().record_path(),
        &target.run,
        &run,
        &root,
    )?;
    let id = generate_catalog_id("command-launch");
    let request = DecisionRequest {
        source_event: EventId(id.clone()),
        operation_id: OperationId(id),
        expected_revision: guard.snapshot().ledger().revision(),
        rationale: "host starts one owned native session; no later TUI input or stop claim".into(),
        changes: vec![Change::BeginNativeLaunch {
            run: target.run.clone(),
        }],
    };
    let (mut saved, pending) =
        guard.commit_registered_launch(target, &directory, &root, request)?;
    let inbox = pending.create_and_commit(&mut saved, |_| Ok(()))?;
    let scope = Arc::new(Scope {
        store: store.clone(),
        target: target.clone(),
        record: saved.record_path().into(),
        run,
        directory,
        inbox,
    });
    Ok((scope, saved))
}
impl Drop for NativeCommandRuntime {
    fn drop(&mut self) {
        kill_held(&self.child);
    }
}
fn kill_held(child: &Mutex<Child>) {
    if let Ok(mut child) = child.lock()
        && matches!(child.try_wait(), Ok(None))
    {
        let _ = child.kill();
    }
}

#[allow(clippy::needless_pass_by_value)] // The worker owns the scope/child arcs for its entire bounded lifetime.
fn execute(
    scope: Arc<Scope>,
    child: Arc<Mutex<Child>>,
    stdout_log: std::fs::File,
    stderr_log: std::fs::File,
    deadline: Duration,
    output: Option<CommandOutputSink>,
) {
    let Ok(mut held) = child.lock() else {
        scope.failed("native child lock unavailable");
        return;
    };
    let (mut stdin, stdout, stderr) = (held.stdin.take(), held.stdout.take(), held.stderr.take());
    drop(held);
    let (Some(mut input), Some(stdout), Some(stderr)) = (stdin.take(), stdout, stderr) else {
        scope.failed("native pipes unavailable");
        kill_held(&child);
        return;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = mpsc::channel();
    let parser = output::Parser::new(scope.run.session.agent);
    let out_stop = Arc::clone(&stop);
    let err_stop = Arc::clone(&stop);
    let err_sender = sender.clone();
    let out_output = output.clone();
    let out = thread::spawn(move || {
        pipe::pump(
            pipe::Pipe::Out(stdout),
            stdout_log,
            out_stop,
            sender,
            Some(parser),
            out_output,
        );
    });
    let err = thread::spawn(move || {
        pipe::pump(
            pipe::Pipe::Err(stderr),
            stderr_log,
            err_stop,
            err_sender,
            None,
            output,
        );
    });
    let (cancel, timer) = mpsc::channel::<()>();
    let held = Arc::clone(&child);
    let timed_out = Arc::new(AtomicBool::new(false));
    let timeout_flag = Arc::clone(&timed_out);
    let watchdog = thread::spawn(move || {
        if matches!(
            timer.recv_timeout(deadline),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            timeout_flag.store(true, Ordering::Release);
            kill_held(&held);
        }
    });
    if let Err(error) = write_input(&scope, &mut input) {
        scope.failed(&format!("native input failed: {error}"));
        kill_held(&child);
    }
    drop(input);
    let mut seen_result = false;
    let mut poisoned = false;
    let exit = loop {
        while let Ok(event) = receiver.try_recv() {
            if !poisoned {
                poisoned = !observe(&scope, &child, event, &mut seen_result);
            }
        }
        let status = child
            .lock()
            .ok()
            .and_then(|mut held| held.try_wait().ok())
            .flatten();
        if let Some(status) = status {
            break status;
        }
        thread::sleep(Duration::from_millis(30));
    };
    stop.store(true, Ordering::Release);
    let _ = out.join();
    let _ = err.join();
    while let Ok(event) = receiver.try_recv() {
        if !poisoned {
            poisoned = !observe(&scope, &child, event, &mut seen_result);
        }
    }
    if timed_out.load(Ordering::Acquire) {
        scope.failed("native command reached its runtime deadline");
    } else if !exit.success() {
        scope.failed(&format!(
            "native command exited with code {:?}; inspect its native logs",
            exit.code()
        ));
    } else if !seen_result {
        scope.failed("native command exited without an attributed result");
    }
    let _ = scope.record(NativeCommandEvent::Exited { code: exit.code() });
    drop(cancel);
    let _ = watchdog.join();
}
fn write_input(scope: &Scope, input: &mut impl Write) -> Result<(), ManagerStoreError> {
    let mut saved = scope.store.locked(&scope.target.manager_id)?;
    if saved.snapshot().revision() != scope.target.configuration_revision {
        return Err(ManagerStoreError::Format(
            "command configuration changed before input".into(),
        ));
    }
    scope.directory.revalidate()?;
    scope.inbox.verify_command_scope(&saved)?;
    let run = saved
        .snapshot()
        .ledger()
        .runs()
        .get(&scope.target.run.run_id)
        .ok_or_else(|| ManagerStoreError::Format("command Run missing".into()))?;
    crate::manager_worker_protocol::validate_saved(
        &scope.target.manager_id,
        &scope.record,
        &scope.target.run,
        run,
    )?;
    let bytes =
        program::input(run).map_err(|error| ManagerStoreError::Format(error.to_string()))?;
    scope.record_locked(&mut saved, NativeCommandEvent::BeginWrite)?;
    if let Err(error) = input.write_all(&bytes).and_then(|()| input.flush()) {
        let _ = scope.record_locked(
            &mut saved,
            NativeCommandEvent::Uncertain {
                reason: format!("native write/flush failed: {error}"),
            },
        );
        return Err(error.into());
    }
    scope.directory.revalidate()?;
    scope.inbox.verify_command_scope(&saved)?;
    scope.record_locked(&mut saved, NativeCommandEvent::Written)
}
fn observe(
    scope: &Scope,
    child: &Mutex<Child>,
    event: output::Observation,
    result: &mut bool,
) -> bool {
    let saved = match event {
        output::Observation::Session(session_id) => {
            scope.record(NativeCommandEvent::SessionBound { session_id })
        }
        output::Observation::Started => match scope.record(NativeCommandEvent::Started) {
            Ok(()) => scope.publish(1, ReceiptPayload::Started),
            Err(error) => Err(error),
        },
        output::Observation::Result { report, failed } => {
            *result = true;
            match scope.record(NativeCommandEvent::Result {
                report: report.clone(),
                is_error: failed,
            }) {
                Ok(()) => scope.publish(2, ReceiptPayload::Result { report }),
                Err(error) => Err(error),
            }
        }
        output::Observation::Error(reason) => {
            scope.failed(&reason);
            kill_held(child);
            return false;
        }
    };
    if let Err(error) = saved {
        scope.failed(&format!("native event could not be saved: {error}"));
        kill_held(child);
        return false;
    }
    true
}

pub fn read_log(
    store: &FileManagerWorkspaces,
    manager: &ManagerId,
    run: &muxdock_core::manager::RunRef,
) -> Result<String, ManagerStoreError> {
    NativeReceiptInbox::reopen_registered(store, manager, run)?.command_log()
}

/// Auto selection currently prefers the locally verified Claude transport, then
/// Codex. Explicit per-task choices are never replaced or retried by this policy.
#[must_use]
pub fn automatic_agent(preferred: muxdock_core::manager::Agent) -> muxdock_core::manager::Agent {
    [
        muxdock_core::manager::Agent::ClaudeCode,
        muxdock_core::manager::Agent::Codex,
    ]
    .into_iter()
    .find(|agent| program::program(*agent).is_ok())
    .unwrap_or(preferred)
}

pub(crate) fn record_not_started(
    store: &FileManagerWorkspaces,
    target: &DispatchTarget,
    reason: &str,
) {
    let Ok(mut saved) = store.locked(&target.manager_id) else {
        return;
    };
    let Some(run) = saved.snapshot().ledger().runs().get(&target.run.run_id) else {
        return;
    };
    if run
        .command
        .as_ref()
        .is_none_or(|state| state.failure.is_some())
    {
        return;
    }
    if crate::manager_worker_protocol::validate_saved(
        &target.manager_id,
        saved.record_path(),
        &target.run,
        run,
    )
    .is_err()
    {
        return;
    }
    let source = generate_catalog_id("command-launch-failure");
    let request = DecisionRequest {
        source_event: EventId(source.clone()),
        operation_id: OperationId(source),
        expected_revision: saved.snapshot().ledger().revision(),
        rationale: "host could not start its original native command".into(),
        changes: vec![Change::NativeCommand {
            run: target.run.clone(),
            event: NativeCommandEvent::Failed {
                reason: output::clip(reason, 4096),
            },
        }],
    };
    let commit = OwnedCommandObservation {
        record: saved.record_path().into(),
        manager: target.manager_id.clone(),
        request,
    };
    let _ = saved.transact_native_command(commit);
}
