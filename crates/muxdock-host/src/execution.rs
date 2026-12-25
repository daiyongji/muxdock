//! Launch journaling, exact runner attachment, and bounded terminal polling.

use crate::{
    config::ToolConfig,
    service::{HostService, error, unavailable},
    store::{SessionRecord, now_ms, read_bounded},
};
use muxdock_platform::host_service::{machine_boot_id, start_session_runner, write_private_atomic};
use muxdock_project_proto::{
    api::{ApiError, ErrorCode, Event, SessionStatus, Tool},
    snapshot::SnapshotPayload,
};
use muxdock_session_runner::protocol::{
    COMPRESSED_SNAPSHOT_FILE, CompressedSnapshot, IPC_VERSION, LEGACY_SNAPSHOT_FILE, NativeTool,
    RunState, RunnerCommand, RunnerConfig, RunnerDescriptor, RunnerReply, RunnerRequest,
    RunnerStatus, TerminalEvent,
};
use muxdock_share_proto::snapshot::TerminalBootstrapV1;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

impl HostService {
    pub(crate) fn run_directory(&self, run: &str) -> PathBuf {
        self.store.directory().join("runs").join(run)
    }

    pub(crate) async fn runner(
        &mut self,
        session: &str,
        command: RunnerCommand,
    ) -> Result<RunnerReply, ApiError> {
        let record = self
            .store
            .state
            .sessions
            .get(session)
            .ok_or_else(|| error(ErrorCode::NotFound, "Session not found"))?
            .clone();
        let directory = self.run_directory(&record.dto.run_id);
        let bytes = read_bounded(&directory.join("descriptor.json"), 16 * 1024)
            .map_err(|_| unavailable())?;
        let descriptor: RunnerDescriptor =
            serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        verify_descriptor(&record, &descriptor, machine_boot_id().as_deref())?;
        let request = RunnerRequest {
            protocol_version: IPC_VERSION,
            run_id: record.dto.run_id.clone(),
            ipc_secret: record.ipc_secret,
            host_generation: self.store.state.generation,
            command,
        };
        if !self.bound_runners.contains(&record.dto.run_id) {
            self.bind_runner(session, &descriptor, &request).await?;
        }
        let reply = ipc(&descriptor.endpoint, request).await?;
        if let RunnerReply::Error { code, message } = reply {
            if code == "snapshot_error" {
                // A failed export is different from a runner still starting.
                // The runner returns a validation reason, never terminal data.
                return Err(error(
                    ErrorCode::Internal,
                    format!("主机无法生成终端快照（{message}）"),
                ));
            }
            return Err(error(
                if code.contains("stale") || code.contains("lease") {
                    ErrorCode::Conflict
                } else {
                    ErrorCode::Unavailable
                },
                message,
            ));
        }
        if let RunnerReply::Status { status } = &reply {
            verify_status(&descriptor, status, self.store.state.generation)?;
        }
        Ok(reply)
    }

    async fn bind_runner(
        &mut self,
        session: &str,
        descriptor: &RunnerDescriptor,
        request: &RunnerRequest,
    ) -> Result<(), ApiError> {
        let bind = RunnerRequest {
            command: RunnerCommand::BindHost,
            ..request.clone()
        };
        if !matches!(ipc(&descriptor.endpoint, bind).await?, RunnerReply::Ok) {
            return Err(unavailable());
        }
        let inspect = RunnerRequest {
            command: RunnerCommand::Status,
            ..request.clone()
        };
        let RunnerReply::Status { status } = ipc(&descriptor.endpoint, inspect).await? else {
            return Err(unavailable());
        };
        verify_status(descriptor, &status, self.store.state.generation)?;
        // A create can reserve control before the independent runner publishes
        // its descriptor. Install that live connection's lease before exposing
        // Running; waiting for periodic renewal makes the first input fail.
        self.install_bound_controller(session, descriptor, request, &status)
            .await?;
        let stored = self
            .store
            .state
            .sessions
            .get_mut(session)
            .ok_or_else(unavailable)?;
        stored.runner_instance = Some(status.instance_id.clone());
        stored.boot_id.clone_from(&status.boot_id);
        // A persisted participant ID is not a live control connection after a
        // Host restart. BindHost has already fenced the old Host's input lease.
        let stale_controller = if self.controllers.contains_key(session) {
            false
        } else {
            let participant = stored.dto.controller_id.take();
            let connection = stored.dto.controller_connection_id.take();
            participant.is_some() || connection.is_some()
        };
        let dto = stored.dto.clone();
        self.commit()?;
        self.bound_runners.insert(descriptor.run_id.clone());
        if stale_controller {
            self.broadcast(
                &dto.project_id,
                &Event::SessionChanged {
                    session: dto.clone(),
                },
            );
        }
        self.apply_status(session, &status);
        if self.fatal {
            return Err(unavailable());
        }
        Ok(())
    }

    async fn install_bound_controller(
        &mut self,
        session: &str,
        descriptor: &RunnerDescriptor,
        request: &RunnerRequest,
        status: &RunnerStatus,
    ) -> Result<(), ApiError> {
        let generation = self.pending_controller_generation(session, status.state);
        let (generation, lease_until_ms) = if let Some(generation) = generation {
            (generation, now_ms().saturating_add(20_000))
        } else {
            self.controllers.remove(session);
            // A higher Host generation already cleared every prior lease. A
            // same-generation retry may have installed one before losing its
            // response, so explicitly revoke that uncertain lease as well.
            if status.controller_generation == 0 {
                return Ok(());
            }
            (status.controller_generation, 0)
        };
        let grant = RunnerRequest {
            command: RunnerCommand::SetController {
                generation,
                lease_until_ms,
            },
            ..request.clone()
        };
        if matches!(ipc(&descriptor.endpoint, grant).await?, RunnerReply::Ok) {
            Ok(())
        } else {
            Err(unavailable())
        }
    }

    fn pending_controller_generation(&self, session: &str, state: RunState) -> Option<u64> {
        if state != RunState::Running {
            return None;
        }
        let record = self.store.state.sessions.get(session)?;
        if record.stop_requested
            || record.dto.control_generation == 0
            || !matches!(
                record.dto.status,
                SessionStatus::Starting | SessionStatus::Running
            )
        {
            return None;
        }
        let connection = self.controllers.get(session)?;
        let (actor, _) = self.engineer(connection, &record.dto.project_id).ok()?;
        if record.dto.controller_id.as_deref() != Some(actor.as_str())
            || record.dto.controller_connection_id.as_deref() != Some(connection.as_str())
        {
            return None;
        }
        Some(record.dto.control_generation)
    }

    pub(crate) async fn prepare_launch(
        &mut self,
        session: &str,
        resume: bool,
    ) -> Result<(), ApiError> {
        let record = self
            .store
            .state
            .sessions
            .get(session)
            .ok_or_else(|| error(ErrorCode::NotFound, "Session not found"))?
            .clone();
        let project = self
            .store
            .state
            .projects
            .get(&record.dto.project_id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Project not found"))?
            .clone();
        let mut tool = self
            .config
            .tools
            .iter()
            .find(|tool| tool.tool == record.dto.tool && tool.program.is_file())
            .ok_or_else(|| {
                error(
                    ErrorCode::ToolUnavailable,
                    "Tool is not installed in the Host service environment",
                )
            })?
            .clone();
        tool.env = effective_environment(&tool.env);
        apply_tool_defaults(tool.tool, &mut tool.env);
        let path = self.config.project_path(&project.path).map_err(|_| {
            error(
                ErrorCode::InvalidRequest,
                "Project directory is no longer permitted",
            )
        })?;
        // The operation and unique run were durably reserved by the caller first.
        let native = launch_native_identity(&record, &tool, &path, resume).await?;
        let args = launch_arguments(&tool, &native, resume).await?;
        let runner_config = RunnerConfig {
            session_id: session.into(),
            run_id: record.dto.run_id.clone(),
            project_id: project.project_id,
            project_path: path,
            program: tool.program.to_string_lossy().into_owned(),
            args,
            env: tool.env,
            cols: record.dto.cols,
            rows: record.dto.rows,
            ipc_secret: record.ipc_secret,
            native_session_id: Some(native.clone()),
            native_tool: Some(match record.dto.tool {
                Tool::Claude => NativeTool::ClaudeCode,
                Tool::Codex => NativeTool::Codex,
                Tool::OpenCode => NativeTool::OpenCode,
            }),
        };
        if let Some(record) = self.store.state.sessions.get_mut(session) {
            record.dto.native_session_id = Some(native);
        }
        self.commit()?;
        let bytes = serde_json::to_vec(&runner_config).map_err(|_| unavailable())?;
        write_private_atomic(
            &self.run_directory(&record.dto.run_id).join("config.json"),
            &bytes,
        )
        .map_err(|_| unavailable())?;
        let mode = self.config.runner_mode();
        let executable = self.config.runner_executable.clone();
        let state = self.store.directory().to_owned();
        let run_id = record.dto.run_id;
        if let Some(record) = self.store.state.sessions.get_mut(session) {
            record.start_requested = true;
        }
        self.commit()?;
        tokio::task::spawn_blocking(move || {
            start_session_runner(mode, &executable, &state, &run_id)
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|err| {
            error(
                ErrorCode::Unavailable,
                format!("Runner start failed: {err}"),
            )
        })?;
        Ok(())
    }

    pub(crate) async fn assign_control(
        &mut self,
        session: &str,
        connection: Option<&str>,
    ) -> Result<(), ApiError> {
        let actor = connection
            .map(|id| self.actor(id).map(|(actor, _)| actor))
            .transpose()?;
        let record = self
            .store
            .state
            .sessions
            .get_mut(session)
            .ok_or_else(|| error(ErrorCode::NotFound, "Session not found"))?;
        let ended = matches!(
            record.dto.status,
            SessionStatus::Exited | SessionStatus::Archived
        );
        if connection.is_some()
            && !matches!(
                record.dto.status,
                SessionStatus::Starting | SessionStatus::Running
            )
        {
            return Err(error(
                ErrorCode::Conflict,
                "Only an active run can accept input control",
            ));
        }
        record.dto.control_generation = record
            .dto
            .control_generation
            .checked_add(1)
            .ok_or_else(unavailable)?;
        record.dto.controller_id = actor;
        record.dto.controller_connection_id = connection.map(str::to_owned);
        let generation = record.dto.control_generation;
        self.controllers.remove(session);
        if let Some(connection) = connection {
            self.controllers.insert(session.into(), connection.into());
        }
        self.commit()?;
        let expiry = if connection.is_some() {
            now_ms().saturating_add(20_000)
        } else {
            0
        };
        let result = if ended {
            Ok(RunnerReply::Ok)
        } else {
            self.runner(
                session,
                RunnerCommand::SetController {
                    generation,
                    lease_until_ms: expiry,
                },
            )
            .await
        };
        let dto = self
            .store
            .state
            .sessions
            .get(session)
            .ok_or_else(unavailable)?
            .dto
            .clone();
        self.broadcast(
            &dto.project_id,
            &Event::SessionChanged {
                session: dto.clone(),
            },
        );
        if result.is_err() && dto.status != SessionStatus::Starting {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(crate) async fn attach(
        &mut self,
        connection: &str,
        session: &str,
        run: &str,
    ) -> Result<(), ApiError> {
        let record = self.session_access(connection, session, run, false)?;
        let (after, snapshot) = self.bootstrap(session, run, &record).await?;
        self.peers
            .get_mut(connection)
            .ok_or_else(unavailable)?
            .attached
            .insert(session.into(), (run.into(), after));
        self.event(
            connection,
            Event::TerminalBootstrap {
                session_id: session.into(),
                run_id: run.into(),
                snapshot,
            },
        );
        if self.actor(connection)?.0 == record.dto.owner_id
            && !self.controllers.contains_key(session)
            && self
                .store
                .state
                .sessions
                .get(session)
                .is_some_and(|current| {
                    matches!(
                        current.dto.status,
                        SessionStatus::Running | SessionStatus::Starting
                    )
                })
        {
            self.assign_control(session, Some(connection)).await?;
        }
        Ok(())
    }

    /// The run's terminal bootstrap and the sequence it was cut at.
    ///
    /// Current runners compress it themselves (ADR-0273); a runner or an
    /// exited run from before that still yields the full JSON state, which is
    /// compressed here.
    pub(crate) async fn bootstrap(
        &mut self,
        session: &str,
        run: &str,
        record: &SessionRecord,
    ) -> Result<(u64, SnapshotPayload), ApiError> {
        match self
            .runner(session, RunnerCommand::CompressedSnapshot)
            .await
        {
            Ok(RunnerReply::CompressedSnapshot { snapshot }) => return checked_bootstrap(snapshot),
            Err(err) if err.code == ErrorCode::Internal => return Err(err),
            _ => {}
        }
        match self.runner(session, RunnerCommand::Snapshot).await {
            Ok(RunnerReply::Snapshot { snapshot }) => return compressed_bootstrap(&snapshot),
            Err(err) if err.code == ErrorCode::Internal => return Err(err),
            _ => {}
        }
        if !matches!(
            record.dto.status,
            SessionStatus::Exited | SessionStatus::Archived
        ) {
            return Err(unavailable());
        }
        let directory = self.run_directory(run);
        if let Ok(bytes) = read_bounded(
            &directory.join(COMPRESSED_SNAPSHOT_FILE),
            COMPRESSED_SNAPSHOT_FILE_MAX_BYTES,
        ) {
            let snapshot = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
            return checked_bootstrap(snapshot);
        }
        let bytes = read_bounded(&directory.join(LEGACY_SNAPSHOT_FILE), 64 * 1024 * 1024)
            .map_err(|_| unavailable())?;
        let snapshot: TerminalBootstrapV1 =
            serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        compressed_bootstrap(&snapshot)
    }

    pub(crate) fn session_access(
        &self,
        connection: &str,
        session: &str,
        run: &str,
        own: bool,
    ) -> Result<SessionRecord, ApiError> {
        let record = self
            .store
            .state
            .sessions
            .get(session)
            .ok_or_else(|| error(ErrorCode::NotFound, "Session not found"))?;
        let (actor, admin) = self.access(connection, &record.dto.project_id)?;
        if record.dto.run_id != run {
            return Err(error(
                ErrorCode::Conflict,
                "The session now has a different run; reopen its current state",
            ));
        }
        if own && !admin && actor != record.dto.owner_id {
            return Err(error(
                ErrorCode::Forbidden,
                "Only this session's owner can manage it",
            ));
        }
        Ok(record.clone())
    }

    pub(crate) async fn tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        let stale: Vec<_> = self
            .peers
            .iter()
            .filter(|(id, peer)| {
                (peer.authorization.is_none()
                    && now_ms().saturating_sub(peer.connected_at_ms) > 15_000)
                    || (peer.authorization.is_some() && self.actor(id).is_err())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.disconnected(&id).await;
            self.send_relay(
                muxdock_project_proto::relay::ClientToRelay::DisconnectPeer { connection_id: id },
            );
        }
        if self.ticks % 10 == 1 {
            self.poll_status().await;
        }
        if self.ticks % 50 == 1 {
            self.renew_control().await;
        }
        if self.ticks % 10 == 2 {
            self.expire_uploads();
        }
        self.poll_output().await;
    }

    async fn poll_status(&mut self) {
        let ids: Vec<_> = self
            .store
            .state
            .sessions
            .values()
            .filter(|record| {
                matches!(
                    record.dto.status,
                    SessionStatus::Starting | SessionStatus::Running | SessionStatus::Interrupted
                )
            })
            .map(|record| record.dto.session_id.clone())
            .collect();
        for id in ids {
            if self
                .store
                .state
                .sessions
                .get(&id)
                .is_some_and(|record| record.stop_requested)
            {
                let _ = self.runner(&id, RunnerCommand::Stop).await;
            }
            let reply = self.runner(&id, RunnerCommand::Status).await;
            let status = match reply {
                Ok(RunnerReply::Status { status }) => Some(status),
                _ => self.persisted_exit(&id),
            };
            if let Some(status) = status {
                self.apply_status(&id, &status);
            } else {
                self.mark_unverified(&id);
            }
        }
    }

    fn mark_unverified(&mut self, session: &str) {
        let launched = self
            .store
            .state
            .sessions
            .get(session)
            .is_some_and(|record| {
                self.run_directory(&record.dto.run_id)
                    .join("launched")
                    .exists()
            });
        let startup_pending = self
            .store
            .state
            .sessions
            .get(session)
            .is_some_and(|record| {
                std::fs::metadata(self.run_directory(&record.dto.run_id).join("config.json"))
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|elapsed| elapsed < std::time::Duration::from_secs(30))
            });
        let Some(record) = self.store.state.sessions.get_mut(session) else {
            return;
        };
        // A freshly requested independent unit may not have published its
        // descriptor yet. Preserve Starting while waiting for that first fact.
        let rebooted = record.boot_id.as_deref() != machine_boot_id().as_deref();
        if record.dto.status == SessionStatus::Starting
            && record.start_requested
            && !rebooted
            && startup_pending
        {
            return;
        }
        // The launch barrier is persisted before starting the independent unit.
        // A reserved record that never reached that barrier cannot own an Agent.
        let new_status = if record.start_requested || record.runner_instance.is_some() || launched {
            SessionStatus::Interrupted
        } else {
            SessionStatus::Exited
        };
        let changed = record.dto.status != new_status || record.dto.controller_id.is_some();
        record.dto.status = new_status;
        record.dto.controller_id = None;
        record.dto.controller_connection_id = None;
        self.controllers.remove(session);
        self.bound_runners.remove(&record.dto.run_id);
        let dto = record.dto.clone();
        if changed && self.commit().is_ok() {
            self.broadcast(
                &dto.project_id,
                &Event::SessionChanged {
                    session: dto.clone(),
                },
            );
        }
    }

    pub(crate) fn persisted_exit(&self, session: &str) -> Option<RunnerStatus> {
        let record = self.store.state.sessions.get(session)?;
        let bytes = read_bounded(
            &self.run_directory(&record.dto.run_id).join("status.json"),
            32 * 1024,
        )
        .ok()?;
        let status: RunnerStatus = serde_json::from_slice(&bytes).ok()?;
        (status.run_id == record.dto.run_id
            && status.state == RunState::Exited
            && record
                .boot_id
                .as_ref()
                .is_none_or(|boot| Some(boot) == status.boot_id.as_ref())
            && record
                .runner_instance
                .as_ref()
                .is_none_or(|instance| *instance == status.instance_id))
        .then_some(status)
    }

    fn apply_status(&mut self, session: &str, status: &RunnerStatus) {
        let Some(record) = self.store.state.sessions.get_mut(session) else {
            return;
        };
        let new_status = if status.state == RunState::Exited {
            SessionStatus::Exited
        } else {
            SessionStatus::Running
        };
        let changed = record.dto.status != new_status
            || record.dto.native_session_id != status.native_session_id;
        record.dto.status = new_status;
        record
            .dto
            .native_session_id
            .clone_from(&status.native_session_id);
        record.boot_id.clone_from(&status.boot_id);
        if new_status == SessionStatus::Exited {
            record.dto.controller_id = None;
            record.dto.controller_connection_id = None;
            self.controllers.remove(session);
        }
        if changed {
            let dto = record.dto.clone();
            if self.commit().is_ok() {
                self.broadcast(
                    &dto.project_id,
                    &Event::SessionChanged {
                        session: dto.clone(),
                    },
                );
                if new_status == SessionStatus::Exited {
                    self.broadcast(
                        &dto.project_id,
                        &Event::SessionExited {
                            session_id: dto.session_id,
                            run_id: dto.run_id,
                            exit_code: status.exit_code.and_then(|code| u32::try_from(code).ok()),
                        },
                    );
                }
            }
        }
    }

    async fn renew_control(&mut self) {
        let controllers: Vec<_> = self
            .controllers
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        for (session, connection) in controllers {
            if self.actor(&connection).is_err() {
                let _ = self.assign_control(&session, None).await;
                continue;
            }
            if let Some(record) = self.store.state.sessions.get(&session) {
                let command = RunnerCommand::SetController {
                    generation: record.dto.control_generation,
                    lease_until_ms: now_ms().saturating_add(20_000),
                };
                let _ = self.runner(&session, command).await;
            }
        }
    }

    async fn poll_output(&mut self) {
        let mut cursors: HashMap<String, (String, u64)> = HashMap::new();
        for peer in self.peers.values() {
            for (session, (run, seq)) in &peer.attached {
                if self
                    .store
                    .state
                    .sessions
                    .get(session)
                    .is_none_or(|record| record.dto.run_id != *run)
                {
                    continue;
                }
                cursors
                    .entry(session.clone())
                    .and_modify(|(_, prior)| *prior = (*prior).min(*seq))
                    .or_insert_with(|| (run.clone(), *seq));
            }
        }
        for (session, (run, after_seq)) in cursors {
            let reply = self
                .runner(
                    &session,
                    RunnerCommand::Read {
                        after_seq,
                        max_bytes: 64 * 1024,
                    },
                )
                .await;
            let recipients: Vec<_> = self
                .peers
                .iter()
                .filter(|(_, peer)| {
                    peer.attached
                        .get(&session)
                        .is_some_and(|(id, _)| id == &run)
                })
                .map(|(id, _)| id.clone())
                .collect();
            match reply {
                Ok(RunnerReply::Events { events, .. }) => {
                    for connection in recipients {
                        if self
                            .session_access(&connection, &session, &run, false)
                            .is_err()
                        {
                            continue;
                        }
                        let previous = self
                            .peers
                            .get(&connection)
                            .and_then(|p| p.attached.get(&session))
                            .map_or(0, |(_, seq)| *seq);
                        let mut latest = previous;
                        for item in events.iter().filter(|event| event.seq > previous) {
                            let event = match &item.event {
                                TerminalEvent::Output { data } => Event::TerminalOutput {
                                    session_id: session.clone(),
                                    run_id: run.clone(),
                                    terminal_seq: item.seq,
                                    bytes: data.clone(),
                                },
                                TerminalEvent::Resize { cols, rows } => Event::TerminalResized {
                                    session_id: session.clone(),
                                    run_id: run.clone(),
                                    terminal_seq: item.seq,
                                    cols: *cols,
                                    rows: *rows,
                                },
                            };
                            self.event(&connection, event);
                            latest = item.seq;
                        }
                        if let Some(peer) = self.peers.get_mut(&connection) {
                            peer.attached.insert(session.clone(), (run.clone(), latest));
                        }
                    }
                }
                Ok(RunnerReply::Gap { .. }) => {
                    for connection in recipients {
                        let _ = self.attach(&connection, &session, &run).await;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Base64 of the 8 MiB compressed snapshot limit plus its JSON envelope.
const COMPRESSED_SNAPSHOT_FILE_MAX_BYTES: u64 = 12 * 1024 * 1024;

fn snapshot_too_large() -> ApiError {
    error(
        ErrorCode::Unavailable,
        "Terminal snapshot exceeds its supported limit",
    )
}

fn checked_bootstrap(snapshot: CompressedSnapshot) -> Result<(u64, SnapshotPayload), ApiError> {
    snapshot
        .payload
        .descriptor()
        .map_err(|_| snapshot_too_large())?;
    Ok((snapshot.base_terminal_seq, snapshot.payload))
}

fn compressed_bootstrap(
    snapshot: &TerminalBootstrapV1,
) -> Result<(u64, SnapshotPayload), ApiError> {
    let payload = SnapshotPayload::encode(snapshot).map_err(|_| snapshot_too_large())?;
    Ok((snapshot.base_terminal_seq.get(), payload))
}

async fn ipc(endpoint: &str, request: RunnerRequest) -> Result<RunnerReply, ApiError> {
    let endpoint = endpoint.to_owned();
    tokio::task::spawn_blocking(move || {
        muxdock_session_runner::transport::request(&endpoint, &request)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())
}

fn verify_descriptor(
    record: &SessionRecord,
    descriptor: &RunnerDescriptor,
    boot: Option<&str>,
) -> Result<(), ApiError> {
    if descriptor.protocol_version != IPC_VERSION
        || descriptor.run_id != record.dto.run_id
        || descriptor.session_id != record.dto.session_id
        || descriptor.project_id != record.dto.project_id
        || record
            .runner_instance
            .as_ref()
            .is_some_and(|instance| *instance != descriptor.instance_id)
        || descriptor.boot_id.as_deref() != boot
        || record
            .boot_id
            .as_ref()
            .is_some_and(|stored| Some(stored) != descriptor.boot_id.as_ref())
    {
        return Err(error(
            ErrorCode::Conflict,
            "Runner identity changed; refusing to attach",
        ));
    }
    Ok(())
}

fn verify_status(
    descriptor: &RunnerDescriptor,
    status: &RunnerStatus,
    generation: u64,
) -> Result<(), ApiError> {
    if status.run_id != descriptor.run_id
        || status.instance_id != descriptor.instance_id
        || status.boot_id != descriptor.boot_id
        || status.child_pid != descriptor.child_pid
        || status.host_generation != generation
    {
        return Err(error(
            ErrorCode::Conflict,
            "The live runner does not match its persisted identity",
        ));
    }
    Ok(())
}

fn prepare_native(
    tool: Tool,
    program: &std::path::Path,
    path: &std::path::Path,
    env: &HashMap<String, String>,
) -> io::Result<String> {
    match tool {
        Tool::Claude => {
            let id = crate::store::new_id()?;
            Ok(format!(
                "{}-{}-4{}-8{}-{}",
                &id[..8],
                &id[8..12],
                &id[13..16],
                &id[17..20],
                &id[20..]
            ))
        }
        Tool::Codex => muxdock_platform::project_native_session::codex::create_codex_session(
            program, path, env,
        ),
        Tool::OpenCode => {
            muxdock_platform::project_native_session::create_opencode_session(program, path, env)
        }
    }
}

async fn launch_native_identity(
    record: &SessionRecord,
    tool: &ToolConfig,
    path: &Path,
    resume: bool,
) -> Result<String, ApiError> {
    if resume {
        return record.dto.native_session_id.clone().ok_or_else(|| {
            error(
                ErrorCode::Conflict,
                "This session has no verified native identity",
            )
        });
    }
    let tool_kind = record.dto.tool;
    let executable = tool.program.clone();
    let environment = tool.env.clone();
    let cwd = path.to_owned();
    tokio::task::spawn_blocking(move || prepare_native(tool_kind, &executable, &cwd, &environment))
        .await
        .map_err(|_| unavailable())?
        .map_err(|err| {
            error(
                ErrorCode::ToolUnavailable,
                format!("Could not prepare the native session: {err}"),
            )
        })
}

/// Launch defaults the desktop also applies (ADR-0015). Claude Code's classic
/// renderer keeps the conversation on the primary screen, where viewers can
/// scroll it and a zoomed relay pane wraps long rows (ADR-0237); its fullscreen
/// renderer uses the alternate screen, which a relay pane only pans. A value set
/// in the tool's `[tools.env]` wins.
fn apply_tool_defaults(tool: Tool, environment: &mut HashMap<String, String>) {
    if tool == Tool::Claude {
        environment
            .entry("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".into())
            .or_insert_with(|| "1".into());
    }
}

fn effective_environment(overrides: &HashMap<String, String>) -> HashMap<String, String> {
    let service_local = muxdock_platform::host_service::SERVICE_LOCAL_ENV_KEYS;
    let mut environment: HashMap<_, _> = std::env::vars()
        .filter(|(key, _)| !service_local.contains(&key.as_str()))
        .collect();
    environment.extend(overrides.clone());
    environment.retain(|key, _| !service_local.contains(&key.as_str()));
    environment
}

async fn launch_arguments(
    tool: &ToolConfig,
    native: &str,
    resume: bool,
) -> Result<Vec<String>, ApiError> {
    let mut args = tool.args.clone();
    match tool.tool {
        Tool::Claude => {
            args.push(if resume { "--resume" } else { "--session-id" }.into());
            args.push(native.to_owned());
        }
        Tool::Codex => {
            let executable = tool.program.clone();
            let environment = tool.env.clone();
            let no_daemon = tokio::task::spawn_blocking(move || {
                muxdock_platform::project_native_session::codex::supports_codex_no_daemon(
                    &executable,
                    &environment,
                )
            })
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| {
                error(
                    ErrorCode::ToolUnavailable,
                    "Cannot inspect the Codex CLI launch capabilities",
                )
            })?;
            if no_daemon {
                args.push("--no-daemon".into());
            }
            args.push("resume".into());
            args.push(native.to_owned());
        }
        Tool::OpenCode => {
            args.push("--session".into());
            args.push(native.to_owned());
        }
    }
    Ok(args)
}

// Server Host is supported on Linux. This process-level fixture exercises its
// Unix PTY/service boundary; Windows keeps the pure controller tests separately.
#[cfg(all(test, unix))]
#[path = "execution_tests.rs"]
mod tests;

#[cfg(test)]
mod tool_default_tests {
    use super::{Tool, apply_tool_defaults};
    use std::collections::HashMap;

    #[test]
    fn claude_starts_on_the_primary_screen_unless_the_admin_says_otherwise() {
        let mut claude = HashMap::new();
        apply_tool_defaults(Tool::Claude, &mut claude);
        assert_eq!(
            claude
                .get("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
                .map(String::as_str),
            Some("1")
        );

        let mut configured = HashMap::from([(
            "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".to_owned(),
            "0".to_owned(),
        )]);
        apply_tool_defaults(Tool::Claude, &mut configured);
        assert_eq!(
            configured
                .get("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
                .map(String::as_str),
            Some("0"),
            "an explicit [tools.env] value wins"
        );

        let mut codex = HashMap::new();
        apply_tool_defaults(Tool::Codex, &mut codex);
        assert!(codex.is_empty());
    }
}
