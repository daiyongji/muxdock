//! Host-side authorization for every visible project operation.

use crate::{
    service::{Authorization, HostService, error, unauthorized, unavailable},
    store::{
        InviteRecord, Operation, ParticipantRecord, SessionRecord, digest, matches_secret, new_id,
        now_ms,
    },
};
use muxdock_project_proto::{
    api::{
        ApiError, ApiResult, Command, ErrorCode, Event, HostStatus, InviteDto, ParticipantDto,
        ProjectDto, SessionDto, SessionStatus, ToolStatus,
    },
    crypto::random_secret,
    upload::UPLOAD_MAX_BYTES,
};
use muxdock_session_runner::protocol::RunnerCommand;

impl HostService {
    pub(crate) async fn execute(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::JoinProject { .. } | Command::Reconnect { .. } | Command::AdminAuth { .. } => {
                self.authenticate_command(connection, command)
            }
            Command::ListProjects
            | Command::ListSessions { .. }
            | Command::ListParticipants { .. }
            | Command::ListInvites { .. }
            | Command::GetHostStatus
            | Command::GetOperation { .. } => self.read_command(connection, command),
            Command::AddProject { .. } => self.add_project_command(connection, command),
            Command::CreateInvite { .. } => self.create_invite_command(connection, command),
            Command::RevokeInvite { .. }
            | Command::RevokeParticipant { .. }
            | Command::SetDraining { .. }
            | Command::TransferSession { .. } => self.admin_command(connection, command).await,
            Command::Attach { .. }
            | Command::Detach { .. }
            | Command::Input { .. }
            | Command::Resize { .. } => self.terminal_command(connection, command).await,
            Command::RequestControl { .. }
            | Command::GrantControl { .. }
            | Command::ReclaimControl { .. } => self.control_command(connection, command).await,
            Command::CreateSession {
                ref project_id,
                ref operation_id,
                ..
            } => {
                self.engineer(connection, project_id)?;
                if let Some(result) = self.replayed(connection, operation_id, &command)? {
                    return Ok(result);
                }
                self.create_session(connection, command).await
            }
            Command::RenameSession { .. }
            | Command::StopSession { .. }
            | Command::ResumeSession { .. }
            | Command::ArchiveSession { .. } => self.manage_session(connection, command).await,
            Command::UploadBegin { .. }
            | Command::UploadChunk { .. }
            | Command::UploadFinish { .. }
            | Command::UploadAbort { .. } => self.upload_command(connection, command),
            Command::ReadTranscript { .. } => self.transcript_command(connection, command).await,
        }
    }

    fn authenticate_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::JoinProject {
                project_id,
                nickname,
                invite_secret,
            } => self.join(connection, &project_id, &nickname, &invite_secret),
            Command::Reconnect {
                project_id,
                participant_secret,
            } => self.reconnect(connection, &project_id, &participant_secret),
            Command::AdminAuth { admin_secret } => {
                if !matches_secret(&admin_secret, &self.store.state.admin_digest) {
                    return Err(unauthorized());
                }
                let peer = self.peers.get_mut(connection).ok_or_else(unauthorized)?;
                let actor = format!("admin-{}", &digest(&peer.public_key)[..16]);
                peer.authorization = Some(Authorization::Admin {
                    actor,
                    expires_at_ms: now_ms().saturating_add(12 * 60 * 60 * 1000),
                });
                Ok(ApiResult::AdminAuthenticated)
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    fn read_command(&self, connection: &str, command: Command) -> Result<ApiResult, ApiError> {
        match command {
            Command::ListProjects => {
                let (_, admin) = self.actor(connection)?;
                let projects = self
                    .store
                    .state
                    .projects
                    .values()
                    .filter(|project| admin || self.access(connection, &project.project_id).is_ok())
                    .cloned()
                    .collect();
                Ok(ApiResult::Projects { projects })
            }
            Command::ListSessions { project_id } => {
                self.access(connection, &project_id)?;
                Ok(ApiResult::Sessions {
                    sessions: self
                        .store
                        .state
                        .sessions
                        .values()
                        .filter(|s| s.dto.project_id == project_id)
                        .map(|s| s.dto.clone())
                        .collect(),
                })
            }
            Command::ListParticipants { project_id } => {
                self.access(connection, &project_id)?;
                Ok(ApiResult::Participants {
                    participants: self
                        .store
                        .state
                        .participants
                        .values()
                        .filter(|p| p.dto.project_id == project_id)
                        .map(|p| p.dto.clone())
                        .collect(),
                })
            }
            Command::ListInvites { project_id } => {
                self.admin(connection)?;
                Ok(ApiResult::Invites {
                    invites: self
                        .store
                        .state
                        .invites
                        .values()
                        .filter(|i| i.dto.project_id == project_id)
                        .map(|i| i.dto.clone())
                        .collect(),
                })
            }
            Command::GetHostStatus => self.host_status(connection),
            Command::GetOperation { operation_id } => {
                let (actor, _) = self.actor(connection)?;
                let operation = self
                    .store
                    .state
                    .operations
                    .get(&operation_key(&actor, &operation_id))
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NotFound,
                            "No recorded operation with that ID for this device",
                        )
                    })?;
                Ok(self.current_result(&operation.result))
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    async fn admin_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::RevokeInvite {
                project_id,
                invite_id,
            } => {
                let actor = self.admin(connection)?;
                let invite = self
                    .store
                    .state
                    .invites
                    .get_mut(&invite_id)
                    .filter(|i| i.dto.project_id == project_id)
                    .ok_or_else(|| error(ErrorCode::NotFound, "Invitation not found"))?;
                invite.dto.revoked = true;
                self.store.audit(&actor, "invite_revoked", &invite_id);
                self.commit()?;
                Ok(ApiResult::Ok)
            }
            Command::RevokeParticipant {
                project_id,
                participant_id,
            } => {
                self.revoke_participant(connection, &project_id, &participant_id)
                    .await
            }
            Command::SetDraining { draining } => {
                let actor = self.admin(connection)?;
                self.store.state.draining = draining;
                self.store.audit(
                    &actor,
                    if draining {
                        "draining_started"
                    } else {
                        "draining_ended"
                    },
                    "host",
                );
                self.commit()?;
                Ok(ApiResult::Ok)
            }
            Command::TransferSession {
                session_id,
                run_id,
                participant_id,
            } => {
                let actor = self.admin(connection)?;
                let record = self.session_access(connection, &session_id, &run_id, true)?;
                let target = self
                    .store
                    .state
                    .participants
                    .get(&participant_id)
                    .filter(|p| {
                        !p.dto.revoked
                            && p.dto.project_id == record.dto.project_id
                            && p.dto.role == muxdock_project_proto::api::ParticipantRole::Engineer
                    })
                    .ok_or_else(|| {
                        error(
                            ErrorCode::InvalidRequest,
                            "Choose an active engineer device in this project",
                        )
                    })?;
                let owner = target.dto.participant_id.clone();
                self.assign_control(&session_id, None).await?;
                if let Some(session) = self.store.state.sessions.get_mut(&session_id) {
                    session.dto.owner_id = owner;
                }
                self.store.audit(&actor, "session_transferred", &session_id);
                self.commit()?;
                let session = self
                    .store
                    .state
                    .sessions
                    .get(&session_id)
                    .ok_or_else(unavailable)?
                    .dto
                    .clone();
                self.broadcast(
                    &session.project_id,
                    &Event::SessionChanged {
                        session: session.clone(),
                    },
                );
                Ok(ApiResult::Session { session })
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    async fn terminal_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::Attach { session_id, run_id } => {
                self.attach(connection, &session_id, &run_id).await?;
                Ok(ApiResult::Ok)
            }
            Command::Detach { session_id, run_id } => {
                self.session_access(connection, &session_id, &run_id, false)?;
                if let Some(peer) = self.peers.get_mut(connection) {
                    peer.attached.remove(&session_id);
                }
                if self
                    .controllers
                    .get(&session_id)
                    .is_some_and(|id| id == connection)
                {
                    self.assign_control(&session_id, None).await?;
                }
                Ok(ApiResult::Ok)
            }
            Command::Input {
                session_id,
                run_id,
                control_generation,
                bytes,
            } => {
                self.input_access(connection, &session_id, &run_id, control_generation)?;
                self.runner(
                    &session_id,
                    RunnerCommand::Input {
                        controller_generation: control_generation,
                        data: bytes,
                    },
                )
                .await?;
                self.note_input(&session_id, &run_id);
                Ok(ApiResult::Ok)
            }
            Command::Resize {
                session_id,
                run_id,
                control_generation,
                cols,
                rows,
            } => {
                self.input_access(connection, &session_id, &run_id, control_generation)?;
                self.runner(
                    &session_id,
                    RunnerCommand::Resize {
                        controller_generation: control_generation,
                        cols,
                        rows,
                    },
                )
                .await?;
                if let Some(record) = self.store.state.sessions.get_mut(&session_id) {
                    record.dto.cols = cols;
                    record.dto.rows = rows;
                }
                self.commit()?;
                Ok(ApiResult::Ok)
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    async fn control_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        match command {
            Command::RequestControl { session_id, run_id } => {
                self.request_control(connection, &session_id, &run_id).await
            }
            Command::GrantControl {
                session_id,
                run_id,
                participant_id,
                control_generation,
            } => {
                let record = self.session_access(connection, &session_id, &run_id, true)?;
                if record.dto.control_generation != control_generation {
                    return Err(error(
                        ErrorCode::Conflict,
                        "Control changed; refresh this session",
                    ));
                }
                let target = self
                    .control_requests
                    .remove(&(session_id.clone(), participant_id))
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NotFound,
                            "That control request is no longer active",
                        )
                    })?;
                self.engineer(&target, &record.dto.project_id)?;
                self.assign_control(&session_id, Some(&target)).await?;
                Ok(ApiResult::Ok)
            }
            Command::ReclaimControl {
                session_id,
                run_id,
                control_generation,
            } => {
                let record = self.session_access(connection, &session_id, &run_id, true)?;
                if record.dto.control_generation != control_generation {
                    return Err(error(
                        ErrorCode::Conflict,
                        "Control changed; refresh this session",
                    ));
                }
                self.assign_control(&session_id, Some(connection)).await?;
                Ok(ApiResult::Ok)
            }
            _ => Err(error(ErrorCode::InvalidRequest, "Unexpected command")),
        }
    }

    fn add_project_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        let Command::AddProject {
            name,
            path,
            allowed_tools,
            max_sessions,
            max_sessions_per_participant,
        } = command
        else {
            return Err(error(ErrorCode::InvalidRequest, "Unexpected command"));
        };
        let actor = self.admin(connection)?;
        if self.store.state.projects.len() >= 64 {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Host project limit reached",
            ));
        }
        let path = self.config.project_path(&path).map_err(|_| {
            error(
                ErrorCode::InvalidRequest,
                "Choose an existing directory inside the Host allowed roots",
            )
        })?;
        let path = path.to_string_lossy().into_owned();
        if self
            .store
            .state
            .projects
            .values()
            .any(|project| project.path == path)
        {
            return Err(error(
                ErrorCode::Conflict,
                "This project directory is already registered",
            ));
        }
        if allowed_tools
            .iter()
            .any(|tool| !self.config.tools.iter().any(|config| config.tool == *tool))
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "Tool is not configured by the Host administrator",
            ));
        }
        let project = ProjectDto {
            project_id: new_id().map_err(|_| unavailable())?,
            name,
            path,
            allowed_tools,
            max_sessions,
            max_sessions_per_participant,
            draining: false,
        };
        self.store
            .state
            .projects
            .insert(project.project_id.clone(), project.clone());
        self.store
            .audit(&actor, "project_added", &project.project_id);
        self.commit()?;
        Ok(ApiResult::Project { project })
    }

    fn create_invite_command(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        let Command::CreateInvite {
            project_id,
            role,
            expires_at_ms,
            uses,
        } = command
        else {
            return Err(error(ErrorCode::InvalidRequest, "Unexpected command"));
        };
        let actor = self.admin(connection)?;
        self.access(connection, &project_id)?;
        if self.store.state.invites.len() >= 4096 {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Invitation capacity reached",
            ));
        }
        if expires_at_ms <= now_ms()
            || expires_at_ms > now_ms().saturating_add(365 * 24 * 60 * 60 * 1000)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "Invitation expiration must be within the next year",
            ));
        }
        let secret = random_secret().map_err(|_| unavailable())?;
        let invite = InviteDto {
            invite_id: new_id().map_err(|_| unavailable())?,
            project_id,
            role,
            expires_at_ms,
            remaining_uses: uses,
            revoked: false,
        };
        self.store.state.invites.insert(
            invite.invite_id.clone(),
            InviteRecord {
                dto: invite.clone(),
                secret_digest: digest(&secret),
            },
        );
        self.store
            .audit(&actor, "invite_created", &invite.invite_id);
        self.commit()?;
        Ok(ApiResult::InviteCreated {
            invite,
            invite_secret: secret,
        })
    }

    fn join(
        &mut self,
        connection: &str,
        project: &str,
        nickname: &str,
        secret: &str,
    ) -> Result<ApiResult, ApiError> {
        let public_key = self
            .peers
            .get(connection)
            .ok_or_else(unauthorized)?
            .public_key
            .clone();
        let id = digest(&format!("{project}:{public_key}"));
        if self
            .store
            .state
            .participants
            .get(&id)
            .is_some_and(|p| p.dto.revoked)
        {
            return Err(error(
                ErrorCode::Forbidden,
                "This device's access was revoked",
            ));
        }
        let invite = self
            .store
            .state
            .invites
            .values()
            .find(|invite| {
                invite.dto.project_id == project
                    && !invite.dto.revoked
                    && invite.dto.expires_at_ms > now_ms()
                    && matches_secret(secret, &invite.secret_digest)
            })
            .ok_or_else(|| {
                error(
                    ErrorCode::Unauthorized,
                    "Invitation is invalid, expired or revoked",
                )
            })?
            .clone();
        let already_admitted = self
            .store
            .state
            .participants
            .get(&id)
            .is_some_and(|p| p.invite_id == invite.dto.invite_id);
        if !already_admitted && invite.dto.remaining_uses == 0 {
            return Err(error(
                ErrorCode::Unauthorized,
                "Invitation has no remaining uses",
            ));
        }
        if self.store.state.participants.len() >= 4096 && !already_admitted {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Host participant limit reached",
            ));
        }
        let participant_secret = random_secret().map_err(|_| unavailable())?;
        let participant = ParticipantDto {
            participant_id: id.clone(),
            project_id: project.into(),
            nickname: nickname.into(),
            role: invite.dto.role,
            revoked: false,
        };
        self.store.state.participants.insert(
            id.clone(),
            ParticipantRecord {
                dto: participant.clone(),
                public_key,
                secret_digest: digest(&participant_secret),
                invite_id: invite.dto.invite_id.clone(),
                expires_at_ms: now_ms().saturating_add(30 * 24 * 60 * 60 * 1000),
            },
        );
        if !already_admitted
            && let Some(stored) = self.store.state.invites.get_mut(&invite.dto.invite_id)
        {
            stored.dto.remaining_uses -= 1;
        }
        self.store.audit(&id, "device_joined", project);
        self.commit()?;
        self.peers
            .get_mut(connection)
            .ok_or_else(unauthorized)?
            .authorization = Some(Authorization::Participant(id));
        self.broadcast(
            project,
            &Event::CatalogChanged {
                project_id: project.into(),
            },
        );
        Ok(ApiResult::Authenticated {
            participant,
            participant_secret,
            upload_max_bytes: UPLOAD_MAX_BYTES,
            transcript_read: true,
        })
    }

    fn reconnect(
        &mut self,
        connection: &str,
        project: &str,
        secret: &str,
    ) -> Result<ApiResult, ApiError> {
        let peer = self.peers.get(connection).ok_or_else(unauthorized)?;
        let id = digest(&format!("{project}:{}", peer.public_key));
        let record = self
            .store
            .state
            .participants
            .get(&id)
            .filter(|p| {
                !p.dto.revoked
                    && p.expires_at_ms > now_ms()
                    && matches_secret(secret, &p.secret_digest)
            })
            .ok_or_else(|| {
                error(
                    ErrorCode::Unauthorized,
                    "Device access expired or was revoked; use a new invitation",
                )
            })?;
        let participant = record.dto.clone();
        self.peers
            .get_mut(connection)
            .ok_or_else(unauthorized)?
            .authorization = Some(Authorization::Participant(id));
        Ok(ApiResult::Authenticated {
            participant,
            participant_secret: secret.into(),
            upload_max_bytes: UPLOAD_MAX_BYTES,
            transcript_read: true,
        })
    }

    fn host_status(&self, connection: &str) -> Result<ApiResult, ApiError> {
        let (_, admin) = self.actor(connection)?;
        let tools = self
            .config
            .tools
            .iter()
            .map(|tool| ToolStatus {
                tool: tool.tool,
                installed: tool.program.is_file(),
                executable: admin.then(|| tool.program.to_string_lossy().into_owned()),
                detail: if tool.program.is_file() {
                    "Tool found; provider login/API configuration belongs to the Host service account"
                } else {
                    "Executable is missing in the Host environment"
                }
                .into(),
            })
            .collect();
        Ok(ApiResult::HostStatus {
            status: HostStatus {
                host_id: self.id.clone(),
                version: env!("CARGO_PKG_VERSION").into(),
                draining: self.store.state.draining,
                tools,
            },
        })
    }

    pub(crate) fn input_access(
        &self,
        connection: &str,
        session: &str,
        run: &str,
        generation: u64,
    ) -> Result<(), ApiError> {
        let record = self.session_access(connection, session, run, false)?;
        self.engineer(connection, &record.dto.project_id)?;
        if record.dto.status != SessionStatus::Running
            || record.dto.control_generation != generation
            || self
                .controllers
                .get(session)
                .is_none_or(|id| id != connection)
        {
            return Err(error(
                ErrorCode::Forbidden,
                "This connection is viewing only or its control lease changed",
            ));
        }
        Ok(())
    }

    async fn request_control(
        &mut self,
        connection: &str,
        session: &str,
        run: &str,
    ) -> Result<ApiResult, ApiError> {
        let record = self.session_access(connection, session, run, false)?;
        let (actor, admin) = self.engineer(connection, &record.dto.project_id)?;
        if actor == record.dto.owner_id || admin {
            self.assign_control(session, Some(connection)).await?;
        } else {
            self.control_requests
                .insert((session.into(), actor.clone()), connection.into());
            let recipients: Vec<_> = self
                .peers
                .keys()
                .filter(|id| {
                    self.actor(id)
                        .is_ok_and(|(id, admin)| admin || id == record.dto.owner_id)
                })
                .cloned()
                .collect();
            for id in recipients {
                self.event(
                    &id,
                    Event::ControlRequested {
                        session_id: session.into(),
                        run_id: run.into(),
                        participant_id: actor.clone(),
                    },
                );
            }
        }
        Ok(ApiResult::Ok)
    }

    async fn revoke_participant(
        &mut self,
        connection: &str,
        project: &str,
        participant: &str,
    ) -> Result<ApiResult, ApiError> {
        let admin = self.admin(connection)?;
        let record = self
            .store
            .state
            .participants
            .get_mut(participant)
            .filter(|p| p.dto.project_id == project)
            .ok_or_else(|| error(ErrorCode::NotFound, "Participant not found"))?;
        record.dto.revoked = true;
        // Revoke the reusable admission paths too: a new key cannot use an old invitation.
        for invite in self
            .store
            .state
            .invites
            .values_mut()
            .filter(|i| i.dto.project_id == project)
        {
            invite.dto.revoked = true;
        }
        self.store
            .audit(&admin, "device_and_project_invites_revoked", participant);
        self.commit()?;
        let connections: Vec<_> = self.peers.iter().filter(|(_, peer)| matches!(&peer.authorization, Some(Authorization::Participant(id)) if id == participant)).map(|(id, _)| id.clone()).collect();
        for id in connections {
            self.event(
                &id,
                Event::AccessRevoked {
                    project_id: project.into(),
                },
            );
            self.disconnected(&id).await;
            self.send_relay(
                muxdock_project_proto::relay::ClientToRelay::DisconnectPeer { connection_id: id },
            );
        }
        // Transfer responsibility to the administrator without claiming all spawned work stopped.
        for session in self
            .store
            .state
            .sessions
            .values_mut()
            .filter(|s| s.dto.owner_id == participant && s.dto.project_id == project)
        {
            session.dto.owner_id.clone_from(&admin);
        }
        self.commit()?;
        self.broadcast(
            project,
            &Event::CatalogChanged {
                project_id: project.into(),
            },
        );
        Ok(ApiResult::Ok)
    }

    fn replayed(
        &self,
        connection: &str,
        operation: &str,
        command: &Command,
    ) -> Result<Option<ApiResult>, ApiError> {
        let (actor, _) = self.actor(connection)?;
        let Some(prior) = self
            .store
            .state
            .operations
            .get(&operation_key(&actor, operation))
        else {
            return Ok(None);
        };
        if prior.fingerprint != fingerprint(command)? {
            return Err(error(
                ErrorCode::Conflict,
                "Operation ID was already used with different parameters",
            ));
        }
        Ok(Some(self.current_result(&prior.result)))
    }

    fn current_result(&self, result: &ApiResult) -> ApiResult {
        if let ApiResult::Session { session } = result
            && let Some(record) = self
                .store
                .state
                .sessions
                .get(&session.session_id)
                .filter(|r| r.dto.run_id == session.run_id)
        {
            return ApiResult::Session {
                session: record.dto.clone(),
            };
        }
        result.clone()
    }

    fn record_operation(
        &mut self,
        actor: &str,
        id: &str,
        command: &Command,
        result: ApiResult,
    ) -> Result<(), ApiError> {
        self.operation_capacity(actor, id)?;
        self.store.state.operations.insert(
            operation_key(actor, id),
            Operation {
                actor: actor.into(),
                fingerprint: fingerprint(command)?,
                result,
            },
        );
        self.commit()
    }

    fn operation_capacity(&self, actor: &str, id: &str) -> Result<(), ApiError> {
        if self.store.state.operations.len() >= 8192
            && !self
                .store
                .state
                .operations
                .contains_key(&operation_key(actor, id))
        {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Operation history capacity reached; administrator maintenance required",
            ));
        }
        Ok(())
    }

    fn launch_capacity(
        &self,
        connection: &str,
        project_id: &str,
        exclude_session: Option<&str>,
    ) -> Result<(), ApiError> {
        let (actor, admin) = self.engineer(connection, project_id)?;
        let project = self
            .store
            .state
            .projects
            .get(project_id)
            .ok_or_else(unavailable)?;
        if self.store.state.draining || project.draining {
            return Err(error(
                ErrorCode::Draining,
                "Host is draining; existing sessions keep running",
            ));
        }
        let active: Vec<_> = self
            .store
            .state
            .sessions
            .values()
            .filter(|s| {
                s.dto.project_id == project_id
                    && exclude_session.is_none_or(|excluded| excluded != s.dto.session_id)
                    && matches!(
                        s.dto.status,
                        SessionStatus::Starting
                            | SessionStatus::Running
                            | SessionStatus::Interrupted
                    )
            })
            .collect();
        if active.len() >= project.max_sessions as usize
            || (!admin
                && active.iter().filter(|s| s.dto.owner_id == actor).count()
                    >= project.max_sessions_per_participant as usize)
        {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Project or device running-session limit reached",
            ));
        }
        Ok(())
    }

    async fn create_session(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        let Command::CreateSession {
            project_id,
            operation_id,
            tool,
            ..
        } = &command
        else {
            return Err(unavailable());
        };
        let (actor, _) = self.engineer(connection, project_id)?;
        let project = self
            .store
            .state
            .projects
            .get(project_id)
            .ok_or_else(unavailable)?
            .clone();
        self.launch_capacity(connection, project_id, None)?;
        if !project.allowed_tools.contains(tool) {
            return Err(error(
                ErrorCode::Forbidden,
                "This tool is not enabled for this project",
            ));
        }
        if !self
            .config
            .tools
            .iter()
            .any(|config| config.tool == *tool && config.program.is_file())
        {
            return Err(error(
                ErrorCode::ToolUnavailable,
                "Tool is unavailable in the Host environment",
            ));
        }
        if self.store.state.sessions.len() >= 4096 || self.store.state.operations.len() >= 8192 {
            return Err(error(
                ErrorCode::QuotaExceeded,
                "Host history capacity reached",
            ));
        }
        let record = fresh_record(&actor, &command)?;
        let session = record.dto.clone();
        self.store
            .state
            .sessions
            .insert(session.session_id.clone(), record);
        self.store
            .audit(&actor, "session_create_reserved", &session.session_id);
        self.record_operation(
            &actor,
            operation_id,
            &command,
            ApiResult::Session {
                session: session.clone(),
            },
        )?;
        if let Err(failure) = self.prepare_launch(&session.session_id, false).await {
            // Preserve the original attempt; retrying its ID never creates another run.
            if let Some(record) = self.store.state.sessions.get_mut(&session.session_id) {
                record.dto.status = if record.start_requested {
                    SessionStatus::Interrupted
                } else {
                    SessionStatus::Exited
                };
            }
            self.commit()?;
            return Err(failure);
        }
        self.assign_control(&session.session_id, Some(connection))
            .await?;
        let session = self
            .store
            .state
            .sessions
            .get(&session.session_id)
            .ok_or_else(unavailable)?
            .dto
            .clone();
        self.broadcast(
            project_id,
            &Event::SessionChanged {
                session: session.clone(),
            },
        );
        Ok(ApiResult::Session { session })
    }

    async fn resume_run(
        &mut self,
        connection: &str,
        operation: &str,
        command: &Command,
        record: &SessionRecord,
    ) -> Result<(), ApiError> {
        let id = record.dto.session_id.clone();
        let (actor, _) = self.actor(connection)?;
        self.launch_capacity(connection, &record.dto.project_id, Some(&id))?;
        let rebooted = record
            .boot_id
            .as_ref()
            .zip(muxdock_platform::host_service::machine_boot_id().as_ref())
            .is_some_and(|(old, current)| old != current);
        if (!matches!(
            record.dto.status,
            SessionStatus::Exited | SessionStatus::Archived
        ) && !rebooted)
            || record.dto.native_session_id.is_none()
        {
            return Err(error(
                ErrorCode::Conflict,
                "Resume requires a confirmed ended run and its exact native session ID",
            ));
        }
        let stored = self
            .store
            .state
            .sessions
            .get_mut(&id)
            .ok_or_else(unavailable)?;
        stored.dto.run_id = new_id().map_err(|_| unavailable())?;
        stored.dto.status = SessionStatus::Starting;
        stored.dto.controller_id = None;
        stored.dto.controller_connection_id = None;
        stored.dto.control_generation += 1;
        stored.ipc_secret = random_secret().map_err(|_| unavailable())?;
        stored.runner_instance = None;
        stored.boot_id = muxdock_platform::host_service::machine_boot_id();
        stored.stop_requested = false;
        stored.start_requested = false;
        let reserved = stored.dto.clone();
        self.record_operation(
            &actor,
            operation,
            command,
            ApiResult::Session { session: reserved },
        )?;
        self.prepare_launch(&id, true).await?;
        self.assign_control(&id, Some(connection)).await?;
        Ok(())
    }

    async fn manage_session(
        &mut self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        let (id, run, operation) = lifecycle_identity(&command)?;
        if let Some(result) = self.replayed(connection, &operation, &command)? {
            return Ok(result);
        }
        let record = self.session_access(connection, &id, &run, true)?;
        let (actor, _) = self.actor(connection)?;
        self.operation_capacity(&actor, &operation)?;
        match &command {
            Command::RenameSession { title, .. } => {
                self.store
                    .state
                    .sessions
                    .get_mut(&id)
                    .ok_or_else(unavailable)?
                    .dto
                    .title
                    .clone_from(title);
            }
            Command::StopSession { .. } => {
                self.store
                    .state
                    .sessions
                    .get_mut(&id)
                    .ok_or_else(unavailable)?
                    .stop_requested = true;
                self.record_operation(
                    &actor,
                    &operation,
                    &command,
                    ApiResult::Session {
                        session: record.dto.clone(),
                    },
                )?;
                self.assign_control(&id, None).await?;
                self.runner(&id, RunnerCommand::Stop).await?;
            }
            Command::ArchiveSession { .. } => {
                if !matches!(
                    record.dto.status,
                    SessionStatus::Exited | SessionStatus::Archived
                ) {
                    return Err(error(
                        ErrorCode::Conflict,
                        "Only an exited session can be archived",
                    ));
                }
                self.store
                    .state
                    .sessions
                    .get_mut(&id)
                    .ok_or_else(unavailable)?
                    .dto
                    .status = SessionStatus::Archived;
            }
            Command::ResumeSession { .. } => {
                self.resume_run(connection, &operation, &command, &record)
                    .await?;
            }
            _ => {}
        }
        let session = self
            .store
            .state
            .sessions
            .get(&id)
            .ok_or_else(unavailable)?
            .dto
            .clone();
        self.store.audit(&actor, "session_managed", &id);
        self.record_operation(
            &actor,
            &operation,
            &command,
            ApiResult::Session {
                session: session.clone(),
            },
        )?;
        self.broadcast(
            &session.project_id,
            &Event::SessionChanged {
                session: session.clone(),
            },
        );
        Ok(ApiResult::Session { session })
    }
}

fn fingerprint(command: &Command) -> Result<String, ApiError> {
    serde_json::to_string(command)
        .map(|json| digest(&json))
        .map_err(|_| unavailable())
}
fn operation_key(actor: &str, operation: &str) -> String {
    digest(&format!("{actor}:{operation}"))
}

fn fresh_record(actor: &str, command: &Command) -> Result<SessionRecord, ApiError> {
    let Command::CreateSession {
        project_id,
        tool,
        title,
        cols,
        rows,
        ..
    } = command
    else {
        return Err(unavailable());
    };
    let session = SessionDto {
        session_id: new_id().map_err(|_| unavailable())?,
        project_id: project_id.clone(),
        owner_id: actor.into(),
        run_id: new_id().map_err(|_| unavailable())?,
        title: if title.is_empty() {
            format!("{tool:?} session")
        } else {
            title.clone()
        },
        tool: *tool,
        status: SessionStatus::Starting,
        controller_id: None,
        controller_connection_id: None,
        control_generation: 0,
        cols: *cols,
        rows: *rows,
        created_at_ms: now_ms(),
        native_session_id: None,
    };
    Ok(SessionRecord {
        dto: session,
        ipc_secret: random_secret().map_err(|_| unavailable())?,
        runner_instance: None,
        boot_id: muxdock_platform::host_service::machine_boot_id(),
        stop_requested: false,
        start_requested: false,
    })
}

fn lifecycle_identity(command: &Command) -> Result<(String, String, String), ApiError> {
    match command {
        Command::RenameSession {
            session_id,
            run_id,
            operation_id,
            ..
        }
        | Command::StopSession {
            session_id,
            run_id,
            operation_id,
        }
        | Command::ResumeSession {
            session_id,
            run_id,
            operation_id,
        }
        | Command::ArchiveSession {
            session_id,
            run_id,
            operation_id,
        } => Ok((session_id.clone(), run_id.clone(), operation_id.clone())),
        _ => Err(unavailable()),
    }
}
