//! Authorization and durable controller-boundary tests; no Agent is launched.
#![allow(clippy::unwrap_used, clippy::panic)]

use crate::{
    config::{HostConfig, ToolConfig},
    service::{HostService, Peer},
    store::{Operation, SessionRecord, Store, digest, new_id, now_ms},
};
use muxdock_platform::host_service::write_private_atomic;
use muxdock_project_proto::{
    api::{
        ApiError, ApiResult, Command, ErrorCode, InviteDto, ParticipantDto, ParticipantRole,
        ProjectDto, SessionDto, SessionStatus, Tool,
    },
    crypto::{ChannelContext, KeyPair, SecureChannel, random_secret},
};
use muxdock_session_runner::protocol::{RunState, RunnerStatus};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
};

struct Fixture {
    host: HostService,
    admin_secret: String,
    _directory: tempfile::TempDir,
}

struct Admission {
    connection: String,
    participant: ParticipantDto,
    secret: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with_broker("ws://127.0.0.1:9/projects/v1/ws")
    }

    fn with_broker(broker_url: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let state_dir = root.join("state");
        let projects = root.join("projects");
        fs::create_dir(&projects).unwrap();
        let (_, admin_secret) = Store::initialize(&state_dir).unwrap();
        // Even if an authorization regression reaches launch, this inert file
        // cannot start a real Agent or spend provider credits.
        let runner = root.join("not-an-executable");
        fs::write(&runner, b"host authorization fixture").unwrap();
        let config = HostConfig {
            broker_url: broker_url.into(),
            web_url: "http://127.0.0.1:9/projects".into(),
            allowed_roots: vec![projects.clone()],
            runner_executable: runner,
            development_runner: true,
            tools: vec![ToolConfig {
                tool: Tool::Claude,
                program: std::env::current_exe().unwrap(),
                args: vec![],
                env: HashMap::default(),
            }],
        };
        write_private_atomic(
            &state_dir.join("config.toml"),
            toml::to_string(&config).unwrap().as_bytes(),
        )
        .unwrap();
        let mut host = HostService::open(&state_dir).unwrap();
        for id in ["project-a", "project-b"] {
            let path = projects.join(id);
            fs::create_dir(&path).unwrap();
            host.store.state.projects.insert(
                id.into(),
                ProjectDto {
                    project_id: id.into(),
                    name: id.into(),
                    path: path.to_string_lossy().into_owned(),
                    allowed_tools: vec![Tool::Claude],
                    max_sessions: 10,
                    max_sessions_per_participant: 3,
                    draining: false,
                },
            );
        }
        host.store.save().unwrap();
        Self {
            _directory: directory,
            host,
            admin_secret,
        }
    }

    fn peer(&mut self, key: &KeyPair) -> String {
        let id = random_secret().unwrap();
        let context = ChannelContext {
            connection_id: id.clone(),
            peer_nonce: random_secret().unwrap(),
            host_nonce: random_secret().unwrap(),
        };
        let channel =
            SecureChannel::new_host(&self.host.key, &key.public_key_hex(), &context).unwrap();
        self.host.peers.insert(
            id.clone(),
            Peer {
                public_key: key.public_key_hex(),
                channel,
                authorization: None,
                attached: BTreeMap::new(),
                connected_at_ms: now_ms(),
                hybrid: None,
            },
        );
        id
    }

    async fn admin(&mut self) -> String {
        let connection = self.peer(&KeyPair::generate().unwrap());
        let result = self
            .host
            .execute(
                &connection,
                Command::AdminAuth {
                    admin_secret: self.admin_secret.clone(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(result, ApiResult::AdminAuthenticated));
        connection
    }

    async fn invitation(
        &mut self,
        admin: &str,
        project: &str,
        role: ParticipantRole,
        uses: u32,
    ) -> (InviteDto, String) {
        let result = self
            .host
            .execute(
                admin,
                Command::CreateInvite {
                    project_id: project.into(),
                    role,
                    expires_at_ms: now_ms() + 60_000,
                    uses,
                },
            )
            .await
            .unwrap();
        let ApiResult::InviteCreated {
            invite,
            invite_secret,
        } = result
        else {
            panic!("expected invitation")
        };
        (invite, invite_secret)
    }

    async fn join(
        &mut self,
        key: &KeyPair,
        project: &str,
        nickname: &str,
        secret: &str,
    ) -> Admission {
        let connection = self.peer(key);
        let result = self
            .host
            .execute(
                &connection,
                Command::JoinProject {
                    project_id: project.into(),
                    nickname: nickname.into(),
                    invite_secret: secret.into(),
                },
            )
            .await
            .unwrap();
        let ApiResult::Authenticated {
            participant,
            participant_secret,
            upload_max_bytes,
            transcript_read,
        } = result
        else {
            panic!("expected participant")
        };
        assert_eq!(
            upload_max_bytes,
            muxdock_project_proto::upload::UPLOAD_MAX_BYTES
        );
        assert!(transcript_read, "the Host answers ReadTranscript");
        Admission {
            connection,
            participant,
            secret: participant_secret,
        }
    }

    fn session(&mut self, owner: &str, project: &str, status: SessionStatus) -> SessionDto {
        let record = session_record(owner, project, status);
        let dto = record.dto.clone();
        self.host
            .store
            .state
            .sessions
            .insert(dto.session_id.clone(), record);
        self.host.store.save().unwrap();
        dto
    }
}

fn session_record(owner: &str, project: &str, status: SessionStatus) -> SessionRecord {
    SessionRecord {
        dto: SessionDto {
            session_id: new_id().unwrap(),
            project_id: project.into(),
            owner_id: owner.into(),
            run_id: new_id().unwrap(),
            title: "original title".into(),
            tool: Tool::Claude,
            status,
            controller_id: None,
            controller_connection_id: None,
            control_generation: 7,
            cols: 120,
            rows: 36,
            created_at_ms: now_ms(),
            native_session_id: Some("exact-provider-id".into()),
        },
        ipc_secret: random_secret().unwrap(),
        runner_instance: None,
        boot_id: muxdock_platform::host_service::machine_boot_id(),
        stop_requested: false,
        start_requested: false,
    }
}

fn denied(result: Result<ApiResult, ApiError>, code: ErrorCode) {
    match result {
        Err(error) => assert_eq!(error.code, code),
        Ok(_) => panic!("unauthorized operation succeeded"),
    }
}

fn rename(session: &SessionDto, operation: &str, title: &str) -> Command {
    Command::RenameSession {
        session_id: session.session_id.clone(),
        run_id: session.run_id.clone(),
        operation_id: operation.into(),
        title: title.into(),
    }
}

fn create(project: &str) -> Command {
    Command::CreateSession {
        project_id: project.into(),
        operation_id: new_id().unwrap(),
        tool: Tool::Claude,
        title: "must not launch".into(),
        cols: 80,
        rows: 24,
    }
}

#[tokio::test]
async fn unauthenticated_and_observer_requests_cannot_cross_project_or_start_agents() {
    let mut fixture = Fixture::new();
    let anonymous = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(
                &anonymous,
                Command::ListSessions {
                    project_id: "project-a".into(),
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    denied(
        fixture.host.execute(&anonymous, create("project-a")).await,
        ErrorCode::Unauthorized,
    );
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 1)
        .await;
    let observer = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "observer",
            &secret,
        )
        .await;
    denied(
        fixture
            .host
            .execute(&observer.connection, create("project-a"))
            .await,
        ErrorCode::Forbidden,
    );
    denied(
        fixture
            .host
            .execute(
                &observer.connection,
                Command::ListSessions {
                    project_id: "project-b".into(),
                },
            )
            .await,
        ErrorCode::Forbidden,
    );
    denied(
        fixture
            .host
            .execute(
                &observer.connection,
                Command::CreateInvite {
                    project_id: "project-a".into(),
                    role: ParticipantRole::Engineer,
                    expires_at_ms: now_ms() + 60_000,
                    uses: 1,
                },
            )
            .await,
        ErrorCode::Forbidden,
    );
    assert!(fixture.host.store.state.sessions.is_empty());
    assert!(!fixture.host.store.directory().join("runs").exists());
    drop(fixture);
}

#[tokio::test]
async fn identical_nicknames_never_inherit_ownership_or_lifecycle_permissions() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 2)
        .await;
    let first = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "same nickname",
            &secret,
        )
        .await;
    let second = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "same nickname",
            &secret,
        )
        .await;
    assert_ne!(
        first.participant.participant_id,
        second.participant.participant_id
    );
    let session = fixture.session(
        &first.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    denied(
        fixture
            .host
            .execute(
                &second.connection,
                rename(&session, "other-rename", "stolen"),
            )
            .await,
        ErrorCode::Forbidden,
    );
    denied(
        fixture
            .host
            .execute(
                &second.connection,
                Command::ArchiveSession {
                    session_id: session.session_id.clone(),
                    run_id: session.run_id.clone(),
                    operation_id: "other-archive".into(),
                },
            )
            .await,
        ErrorCode::Forbidden,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .title,
        "original title"
    );
    assert!(matches!(
        fixture
            .host
            .execute(&first.connection, rename(&session, "owner-rename", "owned"))
            .await
            .unwrap(),
        ApiResult::Session { .. }
    ));
    drop(fixture);
}

#[tokio::test]
async fn lost_last_use_join_response_can_be_recovered_by_the_same_key_only() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (invite, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let key = KeyPair::generate().unwrap();
    let first = fixture.join(&key, "project-a", "engineer", &secret).await;
    let session = fixture.session(
        &first.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    assert_eq!(
        fixture.host.store.state.invites[&invite.invite_id]
            .dto
            .remaining_uses,
        0
    );
    let retry = fixture.join(&key, "project-a", "engineer", &secret).await;
    assert_eq!(
        first.participant.participant_id,
        retry.participant.participant_id
    );
    assert_eq!(
        fixture.host.store.state.invites[&invite.invite_id]
            .dto
            .remaining_uses,
        0
    );
    assert_eq!(fixture.host.store.state.participants.len(), 1);
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .owner_id,
        retry.participant.participant_id
    );
    let intruder = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(
                &intruder,
                Command::JoinProject {
                    project_id: "project-a".into(),
                    nickname: "engineer".into(),
                    invite_secret: secret,
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    drop(fixture);
}

#[tokio::test]
async fn expired_device_rejoins_on_the_same_connection_and_keeps_its_running_session() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, old_invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let key = KeyPair::generate().unwrap();
    let first = fixture
        .join(&key, "project-a", "engineer", &old_invite)
        .await;
    let owner = &first.participant.participant_id;
    let session = fixture.session(owner, "project-a", SessionStatus::Running);
    fixture
        .host
        .store
        .state
        .participants
        .get_mut(owner)
        .unwrap()
        .expires_at_ms = 1;
    let (invite, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let peer = fixture.peer(&key);
    let reconnect = |participant_secret| Command::Reconnect {
        project_id: "project-a".into(),
        participant_secret,
    };
    denied(
        fixture
            .host
            .execute(&peer, reconnect(first.secret.clone()))
            .await,
        ErrorCode::Unauthorized,
    );
    let ApiResult::Authenticated {
        participant,
        participant_secret,
        ..
    } = fixture
        .host
        .execute(
            &peer,
            Command::JoinProject {
                project_id: "project-a".into(),
                nickname: "returning engineer".into(),
                invite_secret: secret,
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected readmission")
    };
    assert_eq!(&participant.participant_id, owner);
    assert_ne!(participant_secret, first.secret);
    assert_eq!(
        fixture.host.store.state.invites[&invite.invite_id]
            .dto
            .remaining_uses,
        0
    );
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id].dto,
        session
    );
    let next = fixture.peer(&key);
    denied(
        fixture.host.execute(&next, reconnect(first.secret)).await,
        ErrorCode::Unauthorized,
    );
    assert!(matches!(
        fixture
            .host
            .execute(&next, reconnect(participant_secret))
            .await
            .unwrap(),
        ApiResult::Authenticated { .. }
    ));
    drop(fixture);
}

#[tokio::test]
async fn reconnect_requires_the_registered_device_and_secret_and_honors_revocation() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let key = KeyPair::generate().unwrap();
    let admitted = fixture.join(&key, "project-a", "owner", &secret).await;
    let other_key = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(
                &other_key,
                Command::Reconnect {
                    project_id: "project-a".into(),
                    participant_secret: admitted.secret.clone(),
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    let same_key = fixture.peer(&key);
    denied(
        fixture
            .host
            .execute(
                &same_key,
                Command::Reconnect {
                    project_id: "project-a".into(),
                    participant_secret: "00".repeat(32),
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    let result = fixture
        .host
        .execute(
            &same_key,
            Command::Reconnect {
                project_id: "project-a".into(),
                participant_secret: admitted.secret.clone(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(result, ApiResult::Authenticated { .. }));
    fixture
        .host
        .execute(
            &admin,
            Command::RevokeParticipant {
                project_id: "project-a".into(),
                participant_id: admitted.participant.participant_id,
            },
        )
        .await
        .unwrap();
    assert!(!fixture.host.peers.contains_key(&same_key));
    assert!(!fixture.host.peers.contains_key(&admitted.connection));
    let revoked = fixture.peer(&key);
    denied(
        fixture
            .host
            .execute(
                &revoked,
                Command::Reconnect {
                    project_id: "project-a".into(),
                    participant_secret: admitted.secret,
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    drop(fixture);
}

#[tokio::test]
async fn management_capability_is_separate_and_guest_status_redacts_executables() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 2)
        .await;
    let peer = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(
                &peer,
                Command::AdminAuth {
                    admin_secret: invite.clone(),
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    denied(
        fixture
            .host
            .execute(
                &peer,
                Command::JoinProject {
                    project_id: "project-a".into(),
                    nickname: "not admin".into(),
                    invite_secret: fixture.admin_secret.clone(),
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    let member = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "engineer",
            &invite,
        )
        .await;
    denied(
        fixture
            .host
            .execute(&member.connection, Command::SetDraining { draining: true })
            .await,
        ErrorCode::Forbidden,
    );
    let ApiResult::HostStatus { status } = fixture
        .host
        .execute(&member.connection, Command::GetHostStatus)
        .await
        .unwrap()
    else {
        panic!("status expected")
    };
    assert!(status.tools.iter().all(|tool| tool.executable.is_none()));
    let ApiResult::HostStatus { status } = fixture
        .host
        .execute(&admin, Command::GetHostStatus)
        .await
        .unwrap()
    else {
        panic!("status expected")
    };
    drop(fixture);
    assert!(status.tools.iter().all(|tool| tool.executable.is_some()));
}

#[tokio::test]
async fn operation_results_are_actor_scoped_and_reused_ids_cannot_change_parameters() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 2)
        .await;
    let first = fixture
        .join(&KeyPair::generate().unwrap(), "project-a", "first", &secret)
        .await;
    let second = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "second",
            &secret,
        )
        .await;
    let session = fixture.session(
        &first.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    let command = rename(&session, "stable-operation", "confirmed");
    fixture
        .host
        .execute(&first.connection, command.clone())
        .await
        .unwrap();
    let audit_count = fixture.host.store.state.audit.len();
    fixture
        .host
        .execute(&first.connection, command)
        .await
        .unwrap();
    assert_eq!(fixture.host.store.state.audit.len(), audit_count);
    denied(
        fixture
            .host
            .execute(
                &first.connection,
                rename(&session, "stable-operation", "different"),
            )
            .await,
        ErrorCode::Conflict,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .title,
        "confirmed"
    );
    let query = Command::GetOperation {
        operation_id: "stable-operation".into(),
    };
    denied(
        fixture
            .host
            .execute(&second.connection, query.clone())
            .await,
        ErrorCode::NotFound,
    );
    let ApiResult::Session { session: result } = fixture
        .host
        .execute(&first.connection, query.clone())
        .await
        .unwrap()
    else {
        panic!("session result expected")
    };
    assert_eq!(result.session_id, session.session_id);
    let other = fixture.session(
        &second.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    fixture
        .host
        .execute(
            &second.connection,
            rename(&other, "stable-operation", "independent"),
        )
        .await
        .unwrap();
    let ApiResult::Session { session: result } = fixture
        .host
        .execute(&second.connection, query)
        .await
        .unwrap()
    else {
        panic!("session result expected")
    };
    drop(fixture);
    assert_eq!(result.session_id, other.session_id);
}

#[tokio::test]
async fn revocation_closes_reusable_invites_but_preserves_other_admitted_devices() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 3)
        .await;
    fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 3)
        .await;
    let (other_project_invite, _) = fixture
        .invitation(&admin, "project-b", ParticipantRole::Engineer, 3)
        .await;
    let removed = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "removed",
            &secret,
        )
        .await;
    let retained_key = KeyPair::generate().unwrap();
    let retained = fixture
        .join(&retained_key, "project-a", "retained", &secret)
        .await;
    let session = fixture.session(
        &removed.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    fixture
        .host
        .execute(
            &admin,
            Command::RevokeParticipant {
                project_id: "project-a".into(),
                participant_id: removed.participant.participant_id,
            },
        )
        .await
        .unwrap();
    assert!(
        fixture
            .host
            .store
            .state
            .invites
            .values()
            .filter(|invite| invite.dto.project_id == "project-a")
            .all(|invite| invite.dto.revoked)
    );
    assert!(
        !fixture.host.store.state.invites[&other_project_invite.invite_id]
            .dto
            .revoked
    );
    let retained_connection = fixture.peer(&retained_key);
    assert!(matches!(
        fixture
            .host
            .execute(
                &retained_connection,
                Command::Reconnect {
                    project_id: "project-a".into(),
                    participant_secret: retained.secret
                }
            )
            .await
            .unwrap(),
        ApiResult::Authenticated { .. }
    ));
    let replacement = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(
                &replacement,
                Command::JoinProject {
                    project_id: "project-a".into(),
                    nickname: "removed".into(),
                    invite_secret: secret,
                },
            )
            .await,
        ErrorCode::Unauthorized,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .owner_id,
        fixture.host.actor(&admin).unwrap().0
    );
    drop(fixture);
}

#[tokio::test]
async fn terminal_input_is_bound_to_connection_and_current_control_generation() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let key = KeyPair::generate().unwrap();
    let owner = fixture.join(&key, "project-a", "owner", &secret).await;
    let second_connection = fixture.peer(&key);
    fixture
        .host
        .execute(
            &second_connection,
            Command::Reconnect {
                project_id: "project-a".into(),
                participant_secret: owner.secret,
            },
        )
        .await
        .unwrap();
    let session = fixture.session(
        &owner.participant.participant_id,
        "project-a",
        SessionStatus::Running,
    );
    fixture
        .host
        .controllers
        .insert(session.session_id.clone(), owner.connection.clone());
    let controlled = &mut fixture
        .host
        .store
        .state
        .sessions
        .get_mut(&session.session_id)
        .unwrap()
        .dto;
    controlled.controller_id = Some(owner.participant.participant_id.clone());
    controlled.controller_connection_id = Some(owner.connection.clone());
    let input = |generation| Command::Input {
        session_id: session.session_id.clone(),
        run_id: session.run_id.clone(),
        control_generation: generation,
        bytes: b"echo must-not-run\r".to_vec(),
    };
    denied(
        fixture.host.execute(&second_connection, input(7)).await,
        ErrorCode::Forbidden,
    );
    denied(
        fixture.host.execute(&owner.connection, input(6)).await,
        ErrorCode::Forbidden,
    );
    // Correct authority reaches the intentionally absent runner; wrong authority
    // above must be rejected first, rather than being reported as transport loss.
    denied(
        fixture.host.execute(&owner.connection, input(7)).await,
        ErrorCode::Unavailable,
    );
    let (_, observer_invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 1)
        .await;
    let observer = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "observer",
            &observer_invite,
        )
        .await;
    fixture
        .host
        .controllers
        .insert(session.session_id.clone(), observer.connection.clone());
    denied(
        fixture.host.execute(&observer.connection, input(7)).await,
        ErrorCode::Forbidden,
    );
    drop(fixture);
}

#[test]
fn controller_lock_and_generation_preserve_the_exact_run_across_reopen() {
    let temporary = tempfile::tempdir().unwrap();
    let directory: PathBuf = temporary.path().canonicalize().unwrap().join("host");
    let (public, _) = Store::initialize(&directory).unwrap();
    let mut store = Store::open(&directory).unwrap();
    let generation = store.state.generation;
    let record = session_record("owner", "project-a", SessionStatus::Running);
    let id = record.dto.session_id.clone();
    let run = record.dto.run_id.clone();
    let ipc_secret = record.ipc_secret.clone();
    store.state.sessions.insert(id.clone(), record);
    store.save().unwrap();
    let runner_record = directory.join("runs").join(&run).join("marker.json");
    write_private_atomic(&runner_record, b"existing runner state").unwrap();
    assert!(Store::open(&directory).is_err());
    assert!(Store::initialize(&directory).is_err());
    drop(store);
    let reopened = Store::open(&directory).unwrap();
    assert_eq!(reopened.state.generation, generation + 1);
    assert_eq!(reopened.state.sessions[&id].dto.run_id, run);
    assert_eq!(reopened.state.sessions[&id].ipc_secret, ipc_secret);
    assert_eq!(fs::read(runner_record).unwrap(), b"existing runner state");
    assert_eq!(
        KeyPair::from_secret_bytes(&reopened.state.host_secret)
            .unwrap()
            .public_key_hex(),
        public
    );
}

#[tokio::test]
async fn resume_rechecks_project_and_device_running_quotas_before_replacing_run() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let owner = fixture
        .join(&KeyPair::generate().unwrap(), "project-a", "owner", &secret)
        .await;
    fixture.session(
        &owner.participant.participant_id,
        "project-a",
        SessionStatus::Running,
    );
    let ended = fixture.session(
        &owner.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    let resume = || Command::ResumeSession {
        session_id: ended.session_id.clone(),
        run_id: ended.run_id.clone(),
        operation_id: new_id().unwrap(),
    };
    fixture
        .host
        .store
        .state
        .projects
        .get_mut("project-a")
        .unwrap()
        .max_sessions = 1;
    denied(
        fixture.host.execute(&owner.connection, resume()).await,
        ErrorCode::QuotaExceeded,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&ended.session_id]
            .dto
            .run_id,
        ended.run_id
    );
    let project = fixture
        .host
        .store
        .state
        .projects
        .get_mut("project-a")
        .unwrap();
    project.max_sessions = 10;
    project.max_sessions_per_participant = 1;
    denied(
        fixture.host.execute(&owner.connection, resume()).await,
        ErrorCode::QuotaExceeded,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&ended.session_id]
            .dto
            .run_id,
        ended.run_id
    );
    drop(fixture);
}

#[tokio::test]
async fn observer_admission_cannot_resume_a_previously_owned_session() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let key = KeyPair::generate().unwrap();
    let (_, engineer_secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let engineer = fixture
        .join(&key, "project-a", "member", &engineer_secret)
        .await;
    let ended = fixture.session(
        &engineer.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    let (_, observer_secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 1)
        .await;
    let observer = fixture
        .join(&key, "project-a", "member", &observer_secret)
        .await;
    assert_eq!(
        observer.participant.participant_id,
        engineer.participant.participant_id
    );
    denied(
        fixture
            .host
            .execute(
                &observer.connection,
                Command::ResumeSession {
                    session_id: ended.session_id.clone(),
                    run_id: ended.run_id.clone(),
                    operation_id: new_id().unwrap(),
                },
            )
            .await,
        ErrorCode::Forbidden,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&ended.session_id]
            .dto
            .run_id,
        ended.run_id
    );
    drop(fixture);
}

#[tokio::test]
async fn full_operation_journal_allows_replay_but_rejects_new_mutations_without_side_effects() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let owner = fixture
        .join(&KeyPair::generate().unwrap(), "project-a", "owner", &secret)
        .await;
    let session = fixture.session(
        &owner.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    let confirmed = rename(&session, "confirmed", "confirmed title");
    fixture
        .host
        .execute(&owner.connection, confirmed.clone())
        .await
        .unwrap();
    while fixture.host.store.state.operations.len() < 8192 {
        let index = fixture.host.store.state.operations.len();
        fixture.host.store.state.operations.insert(
            format!("filler-{index}"),
            Operation {
                actor: "unrelated-actor".into(),
                fingerprint: digest("unrelated"),
                result: ApiResult::Ok,
            },
        );
    }
    fixture.host.store.save().unwrap();
    assert!(matches!(
        fixture
            .host
            .execute(&owner.connection, confirmed)
            .await
            .unwrap(),
        ApiResult::Session { .. }
    ));
    denied(
        fixture
            .host
            .execute(
                &owner.connection,
                rename(&session, "new-operation", "must not change"),
            )
            .await,
        ErrorCode::QuotaExceeded,
    );
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .title,
        "confirmed title"
    );
    assert!(!fixture.host.fatal);
    drop(fixture);
}

#[tokio::test]
async fn interrupted_run_reconciles_a_late_exact_exit_record_without_starting_another_run() {
    let mut fixture = Fixture::new();
    let session = fixture.session("owner", "project-a", SessionStatus::Interrupted);
    let instance = random_secret().unwrap();
    fixture
        .host
        .store
        .state
        .sessions
        .get_mut(&session.session_id)
        .unwrap()
        .runner_instance = Some(instance.clone());
    let mut status = RunnerStatus {
        run_id: "wrong-run".into(),
        instance_id: instance,
        boot_id: muxdock_platform::host_service::machine_boot_id(),
        child_pid: None,
        started_at_ms: now_ms() - 1000,
        exited_at_ms: Some(now_ms()),
        exit_code: Some(0),
        state: RunState::Exited,
        native_session_id: Some("exact-provider-id".into()),
        last_seq: 8,
        host_generation: fixture.host.store.state.generation,
        controller_generation: 7,
    };
    let path = fixture
        .host
        .run_directory(&session.run_id)
        .join("status.json");
    write_private_atomic(&path, &serde_json::to_vec(&status).unwrap()).unwrap();
    fixture.host.tick().await;
    assert_eq!(
        fixture.host.store.state.sessions[&session.session_id]
            .dto
            .status,
        SessionStatus::Interrupted
    );
    status.run_id.clone_from(&session.run_id);
    write_private_atomic(&path, &serde_json::to_vec(&status).unwrap()).unwrap();
    fixture.host.ticks = 10;
    fixture.host.tick().await;
    let result = fixture.host.store.state.sessions[&session.session_id].clone();
    drop(fixture);
    assert_eq!(result.dto.status, SessionStatus::Exited);
    assert_eq!(result.dto.run_id, session.run_id);
    assert!(!result.start_requested);
}

#[tokio::test]
async fn administrator_can_transfer_an_ended_session_without_a_live_runner() {
    let mut fixture = Fixture::new();
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 2)
        .await;
    let original = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "old device",
            &secret,
        )
        .await;
    let target = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "new device",
            &secret,
        )
        .await;
    let ended = fixture.session(
        &original.participant.participant_id,
        "project-a",
        SessionStatus::Exited,
    );
    let result = fixture
        .host
        .execute(
            &admin,
            Command::TransferSession {
                session_id: ended.session_id.clone(),
                run_id: ended.run_id.clone(),
                participant_id: target.participant.participant_id.clone(),
            },
        )
        .await
        .unwrap();
    let ApiResult::Session { session } = result else {
        panic!("session expected")
    };
    assert_eq!(session.owner_id, target.participant.participant_id);
    assert_eq!(session.run_id, ended.run_id);
    assert_eq!(session.native_session_id, ended.native_session_id);
    assert_eq!(session.status, SessionStatus::Exited);
    assert!(!fixture.host.store.directory().join("runs").exists());
    drop(fixture);
}

/// An engineer holding input control of a running session in project-a,
/// plus that project's directory.
async fn controlling_engineer(fixture: &mut Fixture) -> (Admission, SessionDto, PathBuf) {
    let admin = fixture.admin().await;
    let (_, secret) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let owner = fixture
        .join(&KeyPair::generate().unwrap(), "project-a", "owner", &secret)
        .await;
    let session = fixture.session(
        &owner.participant.participant_id,
        "project-a",
        SessionStatus::Running,
    );
    fixture
        .host
        .controllers
        .insert(session.session_id.clone(), owner.connection.clone());
    let record = &mut fixture
        .host
        .store
        .state
        .sessions
        .get_mut(&session.session_id)
        .unwrap()
        .dto;
    record.controller_id = Some(owner.participant.participant_id.clone());
    record.controller_connection_id = Some(owner.connection.clone());
    let project = PathBuf::from(&fixture.host.store.state.projects["project-a"].path);
    (owner, session, project)
}

fn begin(session: &SessionDto, generation: u64, upload: &str, name: &str, size: u64) -> Command {
    Command::UploadBegin {
        session_id: session.session_id.clone(),
        run_id: session.run_id.clone(),
        control_generation: generation,
        upload_id: upload.into(),
        name: name.into(),
        size,
    }
}

fn chunk(upload: &str, offset: u64, bytes: &[u8]) -> Command {
    Command::UploadChunk {
        upload_id: upload.into(),
        offset,
        data: muxdock_project_proto::upload::encode_chunk(bytes),
    }
}

fn finish(upload: &str, bytes: &[u8]) -> Command {
    use sha2::Digest as _;
    Command::UploadFinish {
        upload_id: upload.into(),
        sha256: hex::encode(sha2::Sha256::digest(bytes)),
    }
}

/// Upload `bytes` in two chunks and return the project-relative path.
async fn upload(
    fixture: &mut Fixture,
    connection: &str,
    session: &SessionDto,
    name: &str,
    bytes: &[u8],
) -> String {
    let id = random_secret().unwrap();
    let size = bytes.len() as u64;
    fixture
        .host
        .execute(connection, begin(session, 7, &id, name, size))
        .await
        .unwrap();
    let (first, second) = bytes.split_at(bytes.len() / 2);
    for (offset, part) in [(0, first), (first.len() as u64, second)] {
        if !part.is_empty() {
            fixture
                .host
                .execute(connection, chunk(&id, offset, part))
                .await
                .unwrap();
        }
    }
    let result = fixture
        .host
        .execute(connection, finish(&id, bytes))
        .await
        .unwrap();
    let ApiResult::Uploaded { path } = result else {
        panic!("expected an uploaded path")
    };
    path
}

fn upload_dir_entries(project: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(project.join(".muxdock/upload"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn uploads_need_live_control_and_never_replace_an_existing_file() {
    let mut fixture = Fixture::new();
    let (owner, session, project) = controlling_engineer(&mut fixture).await;
    let admin = fixture.admin().await;
    let (_, observer_invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 1)
        .await;
    let observer = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "observer",
            &observer_invite,
        )
        .await;
    let id = random_secret().unwrap();
    // Viewers and a stale control generation are refused before anything
    // is written.
    denied(
        fixture
            .host
            .execute(&observer.connection, begin(&session, 7, &id, "a.png", 3))
            .await,
        ErrorCode::Forbidden,
    );
    denied(
        fixture
            .host
            .execute(&owner.connection, begin(&session, 6, &id, "a.png", 3))
            .await,
        ErrorCode::Forbidden,
    );
    assert!(!project.join(".muxdock").exists());

    let first = upload(
        &mut fixture,
        &owner.connection,
        &session,
        "a.png",
        b"first image",
    )
    .await;
    assert_eq!(first, ".muxdock/upload/a.png");
    let second = upload(
        &mut fixture,
        &owner.connection,
        &session,
        "a.png",
        b"second",
    )
    .await;
    assert_eq!(second, ".muxdock/upload/a-1.png");
    let empty = upload(&mut fixture, &owner.connection, &session, "empty.txt", b"").await;
    assert_eq!(empty, ".muxdock/upload/empty.txt");
    assert_eq!(fs::read(project.join(&first)).unwrap(), b"first image");
    assert_eq!(fs::read(project.join(&second)).unwrap(), b"second");
    assert_eq!(
        upload_dir_entries(&project),
        ["a-1.png", "a.png", "empty.txt"]
    );
    assert!(
        fixture
            .host
            .store
            .state
            .audit
            .iter()
            .any(|entry| entry.action == "file_uploaded" && entry.object == first)
    );
    drop(fixture);
}

#[tokio::test]
async fn broken_or_abandoned_uploads_are_deleted_and_never_saved() {
    let mut fixture = Fixture::new();
    let (owner, session, project) = controlling_engineer(&mut fixture).await;
    let other = fixture.peer(&KeyPair::generate().unwrap());
    let me = owner.connection.as_str();

    // Out of order: the upload is dropped, so later chunks cannot land.
    let id = random_secret().unwrap();
    fixture
        .host
        .execute(me, begin(&session, 7, &id, "a.bin", 8))
        .await
        .unwrap();
    denied(
        fixture.host.execute(me, chunk(&id, 4, b"late")).await,
        ErrorCode::Conflict,
    );
    denied(
        fixture.host.execute(me, chunk(&id, 0, b"data")).await,
        ErrorCode::NotFound,
    );

    // More bytes than declared.
    let id = random_secret().unwrap();
    fixture
        .host
        .execute(me, begin(&session, 7, &id, "a.bin", 2))
        .await
        .unwrap();
    denied(
        fixture.host.execute(me, chunk(&id, 0, b"toolong")).await,
        ErrorCode::InvalidRequest,
    );

    // Wrong checksum or missing bytes: nothing is saved.
    let id = random_secret().unwrap();
    fixture
        .host
        .execute(me, begin(&session, 7, &id, "a.bin", 4))
        .await
        .unwrap();
    fixture
        .host
        .execute(me, chunk(&id, 0, b"data"))
        .await
        .unwrap();
    denied(
        fixture.host.execute(me, finish(&id, b"else")).await,
        ErrorCode::InvalidRequest,
    );
    let id = random_secret().unwrap();
    fixture
        .host
        .execute(me, begin(&session, 7, &id, "a.bin", 4))
        .await
        .unwrap();
    fixture
        .host
        .execute(me, chunk(&id, 0, b"da"))
        .await
        .unwrap();
    denied(
        fixture.host.execute(me, finish(&id, b"da")).await,
        ErrorCode::InvalidRequest,
    );
    assert!(upload_dir_entries(&project).is_empty());

    // Another connection cannot touch it; the uploader's disconnect deletes it.
    let id = random_secret().unwrap();
    fixture
        .host
        .execute(me, begin(&session, 7, &id, "a.bin", 4))
        .await
        .unwrap();
    assert!(
        fixture
            .host
            .execute(&other, chunk(&id, 0, b"data"))
            .await
            .is_err()
    );
    fixture
        .host
        .execute(me, chunk(&id, 0, b"da"))
        .await
        .unwrap();
    assert_eq!(
        upload_dir_entries(&project).len(),
        1,
        "one .part in progress"
    );
    fixture.host.disconnected(me).await;
    assert!(upload_dir_entries(&project).is_empty());
    drop(fixture);
}

#[tokio::test]
async fn upload_limits_and_idle_timeout() {
    let mut fixture = Fixture::new();
    let (owner, session, project) = controlling_engineer(&mut fixture).await;
    let me = owner.connection.as_str();
    let too_big = muxdock_project_proto::upload::UPLOAD_MAX_BYTES + 1;
    let request = muxdock_project_proto::api::Request {
        id: "r1".into(),
        command: begin(&session, 7, "u1", "a.bin", too_big),
    };
    assert!(
        request.validate().is_err(),
        "oversize uploads fail validation"
    );
    for _ in 0..4 {
        let id = random_secret().unwrap();
        fixture
            .host
            .execute(me, begin(&session, 7, &id, "a.bin", 1))
            .await
            .unwrap();
    }
    denied(
        fixture
            .host
            .execute(me, begin(&session, 7, "fifth", "a.bin", 1))
            .await,
        ErrorCode::QuotaExceeded,
    );
    fixture.host.age_uploads_for_test(10 * 60 * 1000);
    fixture.host.expire_uploads();
    assert!(upload_dir_entries(&project).is_empty());
    fixture
        .host
        .execute(me, begin(&session, 7, "sixth", "a.bin", 1))
        .await
        .unwrap();
    drop(fixture);
}

/// The files a running Claude session leaves for Session Connect reads
/// (ADR-0287): the run's config naming its Claude directory, the runner's
/// descriptor with the Agent's pid, Claude's manifest and its transcript.
fn claude_transcript_files(fixture: &Fixture, session: &SessionDto, project: &std::path::Path) {
    use muxdock_session_runner::protocol::{NativeTool, RunnerConfig, RunnerDescriptor};
    let claude = fixture
        .host
        .store
        .directory()
        .parent()
        .unwrap()
        .join("claude");
    let run = fixture.host.run_directory(&session.run_id);
    let config = RunnerConfig {
        session_id: session.session_id.clone(),
        run_id: session.run_id.clone(),
        project_id: session.project_id.clone(),
        project_path: project.to_owned(),
        program: "/usr/bin/true".into(),
        args: vec![],
        env: HashMap::from([(
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude.to_string_lossy().into_owned(),
        )]),
        cols: 80,
        rows: 24,
        ipc_secret: random_secret().unwrap(),
        native_session_id: session.native_session_id.clone(),
        native_tool: Some(NativeTool::ClaudeCode),
    };
    write_private_atomic(
        &run.join("config.json"),
        &serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let descriptor = RunnerDescriptor {
        protocol_version: 1,
        run_id: session.run_id.clone(),
        session_id: session.session_id.clone(),
        project_id: session.project_id.clone(),
        instance_id: "instance".into(),
        boot_id: None,
        runner_pid: 1,
        child_pid: Some(4242),
        endpoint: "unused".into(),
    };
    write_private_atomic(
        &run.join("descriptor.json"),
        &serde_json::to_vec(&descriptor).unwrap(),
    )
    .unwrap();
    let id = session.native_session_id.as_deref().unwrap();
    let transcripts =
        claude
            .join("projects")
            .join(muxdock_core::project_view::encode_project_path(
                &project.to_string_lossy(),
            ));
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(transcripts.join(format!("{id}.jsonl")), b"hello\n").unwrap();
    fs::create_dir_all(claude.join("sessions")).unwrap();
    fs::write(
        claude.join("sessions").join("4242.json"),
        format!(r#"{{"pid":4242,"sessionId":"{id}","status":"idle"}}"#),
    )
    .unwrap();
}

fn read_transcript(session: &SessionDto, run: &str, binding: Option<&str>) -> Command {
    Command::ReadTranscript {
        session_id: session.session_id.clone(),
        run_id: run.into(),
        binding: binding.map(str::to_owned),
        offset: 0,
        max_bytes: 1024,
    }
}

#[tokio::test]
async fn transcript_reads_answer_engineers_of_the_current_run() {
    use muxdock_project_proto::api::{AgentStatusDto, TranscriptReadDto};
    let mut fixture = Fixture::new();
    let (owner, session, project) = controlling_engineer(&mut fixture).await;
    claude_transcript_files(&fixture, &session, &project);
    let id = session.native_session_id.clone().unwrap();

    let result = fixture
        .host
        .execute(
            &owner.connection,
            read_transcript(&session, &session.run_id, Some(&id)),
        )
        .await
        .unwrap();
    let ApiResult::Transcript {
        binding,
        status,
        input_idle_ms,
        read,
    } = result
    else {
        panic!("expected a transcript answer")
    };
    assert_eq!(binding.as_deref(), Some(id.as_str()));
    assert_eq!(status, Some(AgentStatusDto::Idle));
    assert_eq!(input_idle_ms, None, "nobody typed yet");
    assert_eq!(read, TranscriptReadDto::bytes(6, b"hello\n"));

    // An accepted keystroke starts the input clock; the status is not
    // persisted or broadcast.
    fixture
        .host
        .note_input(&session.session_id, &session.run_id);
    let ApiResult::Transcript { input_idle_ms, .. } = fixture
        .host
        .execute(
            &owner.connection,
            read_transcript(&session, &session.run_id, None),
        )
        .await
        .unwrap()
    else {
        panic!("expected a transcript answer")
    };
    assert!(input_idle_ms.is_some_and(|idle| idle < 60_000));

    // Another engineer of the project may read without holding control.
    let admin = fixture.admin().await;
    let (_, engineer_invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Engineer, 1)
        .await;
    let engineer = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "carol",
            &engineer_invite,
        )
        .await;
    assert!(matches!(
        fixture
            .host
            .execute(
                &engineer.connection,
                read_transcript(&session, &session.run_id, Some("another-id")),
            )
            .await
            .unwrap(),
        ApiResult::Transcript {
            read: TranscriptReadDto::BindingChanged,
            ..
        }
    ));

    drop(fixture);
}

#[tokio::test]
async fn transcript_reads_refuse_old_runs_observers_and_outsiders() {
    let mut fixture = Fixture::new();
    let (owner, session, project) = controlling_engineer(&mut fixture).await;
    claude_transcript_files(&fixture, &session, &project);
    let admin = fixture.admin().await;
    denied(
        fixture
            .host
            .execute(
                &owner.connection,
                read_transcript(&session, "older-run", None),
            )
            .await,
        ErrorCode::Conflict,
    );
    let (_, observer_invite) = fixture
        .invitation(&admin, "project-a", ParticipantRole::Observer, 1)
        .await;
    let observer = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-a",
            "bob",
            &observer_invite,
        )
        .await;
    denied(
        fixture
            .host
            .execute(
                &observer.connection,
                read_transcript(&session, &session.run_id, None),
            )
            .await,
        ErrorCode::Forbidden,
    );
    let (_, other_invite) = fixture
        .invitation(&admin, "project-b", ParticipantRole::Engineer, 1)
        .await;
    let outsider = fixture
        .join(
            &KeyPair::generate().unwrap(),
            "project-b",
            "vega",
            &other_invite,
        )
        .await;
    denied(
        fixture
            .host
            .execute(
                &outsider.connection,
                read_transcript(&session, &session.run_id, None),
            )
            .await,
        ErrorCode::Forbidden,
    );
    let anonymous = fixture.peer(&KeyPair::generate().unwrap());
    denied(
        fixture
            .host
            .execute(&anonymous, read_transcript(&session, &session.run_id, None))
            .await,
        ErrorCode::Unauthorized,
    );
    drop(fixture);
}

// Nursery false positive: each test uses its fixture (which owns the Host's
// temporary state directory) through its last statement.
#[allow(clippy::significant_drop_tightening)]
mod hybrid {
    use super::Fixture;
    use crate::service::Outbound;
    use muxdock_project_proto::{
        api::{ApiResult, Command, HostMessage, Request},
        crypto::{
            ChannelContext, KeyPair, SealedFrame, SecureChannel, hybrid_nonce, random_secret,
        },
        relay::{ClientToRelay, RelayToClient},
    };
    use tokio::sync::mpsc;

    fn wire(fixture: &mut Fixture) -> mpsc::Receiver<Outbound> {
        let (sender, receiver) = mpsc::channel(16);
        fixture.host.outgoing = Some(sender);
        receiver
    }

    async fn join(
        fixture: &mut Fixture,
        outbound: &mut mpsc::Receiver<Outbound>,
        device: &KeyPair,
        peer_nonce: String,
    ) -> (String, ChannelContext) {
        let connection_id = random_secret().unwrap();
        fixture
            .host
            .incoming(RelayToClient::PeerJoined {
                connection_id: connection_id.clone(),
                device_public_key: device.public_key_hex(),
                peer_nonce: peer_nonce.clone(),
            })
            .await
            .unwrap();
        let ClientToRelay::ToPeerHello { host_nonce, .. } = outbound.recv().await.unwrap().packet
        else {
            panic!("expected the Host hello first")
        };
        let context = ChannelContext {
            connection_id: connection_id.clone(),
            peer_nonce,
            host_nonce,
        };
        (connection_id, context)
    }

    async fn send(fixture: &mut Fixture, connection_id: &str, frame: SealedFrame) {
        fixture
            .host
            .incoming(RelayToClient::FromPeer {
                connection_id: connection_id.into(),
                frame,
            })
            .await
            .unwrap();
    }

    async fn admin_round_trip(
        fixture: &mut Fixture,
        outbound: &mut mpsc::Receiver<Outbound>,
        connection_id: &str,
        peer: &mut SecureChannel,
    ) {
        let request = Request {
            id: "request-1".into(),
            command: Command::AdminAuth {
                admin_secret: fixture.admin_secret.clone(),
            },
        };
        let frame = peer.seal(&serde_json::to_vec(&request).unwrap()).unwrap();
        send(fixture, connection_id, frame).await;
        let ClientToRelay::ToPeer { frame, .. } = outbound.recv().await.unwrap().packet else {
            panic!("expected a response frame")
        };
        let HostMessage::Response { response } =
            serde_json::from_slice(&peer.open(&frame).unwrap()).unwrap()
        else {
            panic!("expected a response")
        };
        assert!(matches!(response.result, Ok(ApiResult::AdminAuthenticated)));
    }

    #[tokio::test]
    async fn hybrid_peer_gets_an_offer_and_its_answer_upgrades_the_channel() {
        let mut fixture = Fixture::new();
        let mut outbound = wire(&mut fixture);
        let device = KeyPair::generate().unwrap();
        let (connection_id, context) = join(
            &mut fixture,
            &mut outbound,
            &device,
            hybrid_nonce().unwrap(),
        )
        .await;
        assert!(context.hybrid());
        let ClientToRelay::ToPeer { frame: offer, .. } = outbound.recv().await.unwrap().packet
        else {
            panic!("expected the hybrid offer right behind the hello")
        };
        let mut peer =
            SecureChannel::new_peer(&device, &fixture.host.key.public_key_hex(), &context).unwrap();
        let answer = peer.accept_hybrid_offer(&offer).unwrap();
        send(&mut fixture, &connection_id, answer).await;
        assert!(fixture.host.peers[&connection_id].channel.is_hybrid());
        assert!(fixture.host.peers[&connection_id].hybrid.is_none());
        admin_round_trip(&mut fixture, &mut outbound, &connection_id, &mut peer).await;
    }

    #[tokio::test]
    async fn classical_peer_still_connects_to_a_hybrid_host() {
        let mut fixture = Fixture::new();
        let mut outbound = wire(&mut fixture);
        let device = KeyPair::generate().unwrap();
        let (connection_id, context) = join(
            &mut fixture,
            &mut outbound,
            &device,
            random_secret().unwrap(),
        )
        .await;
        assert!(!context.hybrid());
        assert!(
            outbound.try_recv().is_err(),
            "no offer for a classical peer"
        );
        let mut peer =
            SecureChannel::new_peer(&device, &fixture.host.key.public_key_hex(), &context).unwrap();
        admin_round_trip(&mut fixture, &mut outbound, &connection_id, &mut peer).await;
        assert!(!fixture.host.peers[&connection_id].channel.is_hybrid());
    }

    #[tokio::test]
    async fn hybrid_peer_that_skips_the_answer_is_disconnected() {
        let mut fixture = Fixture::new();
        let mut outbound = wire(&mut fixture);
        let device = KeyPair::generate().unwrap();
        let (connection_id, context) = join(
            &mut fixture,
            &mut outbound,
            &device,
            hybrid_nonce().unwrap(),
        )
        .await;
        let _offer = outbound.recv().await.unwrap();
        let mut peer =
            SecureChannel::new_peer(&device, &fixture.host.key.public_key_hex(), &context).unwrap();
        let request = Request {
            id: "request-1".into(),
            command: Command::AdminAuth {
                admin_secret: fixture.admin_secret.clone(),
            },
        };
        let frame = peer.seal(&serde_json::to_vec(&request).unwrap()).unwrap();
        send(&mut fixture, &connection_id, frame).await;
        assert!(!fixture.host.peers.contains_key(&connection_id));
        assert!(matches!(
            outbound.recv().await.unwrap().packet,
            ClientToRelay::DisconnectPeer { .. }
        ));
    }

    /// Real relay, real Host transport, real native client: both ends tag
    /// their nonces, so the channel must upgrade for the request to succeed.
    #[tokio::test]
    async fn relay_carries_the_hybrid_upgrade_between_native_client_and_host() {
        use muxdock_broker::{config::BrokerConfig, server};
        use muxdock_project_client::{ClientOptions, connect_endpoint};
        use std::time::Duration;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let broker = tokio::spawn(server::serve_with_shutdown(listener, config, async move {
            let _ = stopped.await;
        }));
        let endpoint = format!("ws://{address}/projects/v1/ws");
        let mut fixture = Fixture::with_broker(&endpoint);
        let host_public = fixture.host.key.public_key_hex();
        let admin_secret = fixture.admin_secret.clone();
        let client = async {
            let device = KeyPair::generate().unwrap();
            // The Host registers asynchronously; retry until the route exists.
            for _ in 0..100 {
                if let Ok(connection) =
                    connect_endpoint(&endpoint, &host_public, &device, ClientOptions::default())
                        .await
                {
                    return connection
                        .handle
                        .request(Command::AdminAuth {
                            admin_secret: admin_secret.clone(),
                        })
                        .await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("the Host never registered with the relay");
        };
        let result = tokio::select! {
            result = client => result,
            served = fixture.host.serve() => panic!("Host transport ended: {served:?}"),
        };
        assert!(matches!(result, Ok(ApiResult::AdminAuthenticated)));
        assert!(
            fixture
                .host
                .peers
                .values()
                .any(|peer| peer.channel.is_hybrid()),
            "the Host side of the channel upgraded"
        );
        stop.send(()).unwrap();
        broker.await.unwrap().unwrap();
    }
}

/// Exited runs bootstrap from the runner's final state on disk (ADR-0273).
// Nursery false positive, as for `hybrid`: the fixture owns the state directory.
#[allow(clippy::significant_drop_tightening)]
mod bootstrap {
    use super::{Fixture, session_record};
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
    use muxdock_platform::host_service::write_private_atomic;
    use muxdock_project_proto::{
        api::{ErrorCode, SessionStatus},
        snapshot::SnapshotPayload,
    };
    use muxdock_session_runner::protocol::{
        COMPRESSED_SNAPSHOT_FILE, CompressedSnapshot, LEGACY_SNAPSHOT_FILE,
    };
    use muxdock_share_proto::{payload::TerminalSeq, snapshot::TerminalBootstrapV1};

    fn terminal_state(seq: u64) -> TerminalBootstrapV1 {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 }));
        parser.feed("final output · 最后的输出\r\n$ ".as_bytes());
        parser
            .export_terminal_bootstrap(TerminalSeq::new(seq))
            .unwrap()
    }

    #[tokio::test]
    async fn exited_run_bootstraps_from_the_compressed_file() {
        let mut fixture = Fixture::new();
        let record = session_record("owner", "project-a", SessionStatus::Exited);
        let directory = fixture.host.run_directory(&record.dto.run_id);
        let state = terminal_state(42);
        let stored = CompressedSnapshot {
            base_terminal_seq: 42,
            payload: SnapshotPayload::encode(&state).unwrap(),
        };
        write_private_atomic(
            &directory.join(COMPRESSED_SNAPSHOT_FILE),
            &serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        let (after, payload) = fixture
            .host
            .bootstrap(&record.dto.session_id, &record.dto.run_id, &record)
            .await
            .unwrap();
        assert_eq!(after, 42);
        assert_eq!(payload.decode().unwrap(), state);
    }

    #[tokio::test]
    async fn exited_run_from_an_older_runner_still_bootstraps_from_snapshot_json() {
        let mut fixture = Fixture::new();
        let record = session_record("owner", "project-a", SessionStatus::Archived);
        let directory = fixture.host.run_directory(&record.dto.run_id);
        let state = terminal_state(7);
        write_private_atomic(
            &directory.join(LEGACY_SNAPSHOT_FILE),
            &serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        let (after, payload) = fixture
            .host
            .bootstrap(&record.dto.session_id, &record.dto.run_id, &record)
            .await
            .unwrap();
        assert_eq!(after, 7);
        assert_eq!(payload.decode().unwrap(), state);
    }

    #[tokio::test]
    async fn oversized_or_unreachable_bootstraps_are_refused() {
        let mut fixture = Fixture::new();
        let record = session_record("owner", "project-a", SessionStatus::Exited);
        let directory = fixture.host.run_directory(&record.dto.run_id);
        let mut payload = SnapshotPayload::encode(&terminal_state(1)).unwrap();
        payload.compressed_base64.push_str("AAAA");
        write_private_atomic(
            &directory.join(COMPRESSED_SNAPSHOT_FILE),
            &serde_json::to_vec(&CompressedSnapshot {
                base_terminal_seq: 1,
                payload,
            })
            .unwrap(),
        )
        .unwrap();
        let error = fixture
            .host
            .bootstrap(&record.dto.session_id, &record.dto.run_id, &record)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        // A running session never falls back to a file: its runner is the truth.
        let running = session_record("owner", "project-a", SessionStatus::Running);
        assert!(
            fixture
                .host
                .bootstrap(&running.dto.session_id, &running.dto.run_id, &running)
                .await
                .is_err()
        );
    }
}
