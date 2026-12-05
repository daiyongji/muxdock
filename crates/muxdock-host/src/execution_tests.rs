use super::*;
use crate::{
    config::HostConfig,
    service::{Authorization, Outbound, Peer},
    store::Store,
};
use muxdock_project_proto::{
    api::{ProjectDto, SessionDto},
    crypto::{ChannelContext, KeyPair, SecureChannel, random_secret},
};
use std::{
    collections::BTreeMap,
    io::{BufRead, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const SESSION: &str = "session";
const RUN: &str = "0123456789abcdef0123456789abcdef";
const PROJECT: &str = "project";
const SECRET: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    _directory: tempfile::TempDir,
    state: PathBuf,
    child: Child,
}

impl Fixture {
    fn start() -> Result<(Self, HostService), Box<dyn std::error::Error>> {
        Self::start_with_barrier(false)
    }

    fn start_with_barrier(paused: bool) -> Result<(Self, HostService), Box<dyn std::error::Error>> {
        // Under macOS's long per-user TMPDIR, state/runs/<run>/runner.sock
        // passes the 104-byte Unix socket path limit.
        let directory = if cfg!(unix) {
            tempfile::tempdir_in("/tmp")?
        } else {
            tempfile::tempdir()?
        };
        let root = directory.path().canonicalize()?;
        let state = root.join("state");
        let project = root.join("project");
        std::fs::create_dir(&project)?;
        Store::initialize(&state)?;
        let executable = std::env::current_exe()?;
        let config = HostConfig {
            broker_url: "ws://127.0.0.1:9/projects/v1/ws".into(),
            web_url: "http://127.0.0.1:9/projects".into(),
            allowed_roots: vec![project.clone()],
            runner_executable: executable.clone(),
            development_runner: true,
            tools: Vec::new(),
        };
        write_private_atomic(
            &state.join("config.toml"),
            toml::to_string(&config)?.as_bytes(),
        )?;
        let mut host = HostService::open(&state)?;
        seed_record(&mut host, &project);
        host.store.save()?;
        let runner = RunnerConfig {
            session_id: SESSION.into(),
            run_id: RUN.into(),
            project_id: PROJECT.into(),
            project_path: project,
            program: executable.to_string_lossy().into_owned(),
            args: vec![
                "--ignored".into(),
                "--exact".into(),
                "execution::tests::pty_fixture".into(),
                "--nocapture".into(),
            ],
            env: HashMap::from([
                ("MUXDOCK_HOST_PTY_FIXTURE".into(), "1".into()),
                (
                    "MUXDOCK_HOST_PTY_MARKER".into(),
                    host.config.allowed_roots[0]
                        .join("fixture-entered.txt")
                        .to_string_lossy()
                        .into_owned(),
                ),
            ]),
            cols: 80,
            rows: 24,
            ipc_secret: SECRET.into(),
            native_session_id: None,
            native_tool: None,
        };
        write_private_atomic(
            &state.join("runs").join(RUN).join("config.json"),
            &serde_json::to_vec(&runner)?,
        )?;
        let mut command = Command::new(executable);
        command
            .args([
                "--ignored",
                "--exact",
                "execution::tests::runner_fixture",
                "--nocapture",
            ])
            .env("MUXDOCK_HOST_RUNNER_FIXTURE", &state)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if paused {
            command.env("MUXDOCK_HOST_RUNNER_BARRIER", state.join("start-runner"));
        }
        muxdock_platform::configure_background_command(&mut command);
        let child = command.spawn()?;
        Ok((
            Self {
                _directory: directory,
                state,
                child,
            },
            host,
        ))
    }

    fn descriptor(&self) -> io::Result<RunnerDescriptor> {
        let bytes = std::fs::read(self.state.join("runs").join(RUN).join("descriptor.json"))?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }

    fn release_runner(&self) -> io::Result<()> {
        std::fs::write(self.state.join("start-runner"), b"start")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if let Ok(descriptor) = self.descriptor() {
            let request = RunnerRequest {
                protocol_version: IPC_VERSION,
                run_id: RUN.into(),
                ipc_secret: SECRET.into(),
                host_generation: u64::MAX,
                command: RunnerCommand::BindHost,
            };
            let _ = muxdock_session_runner::transport::request(&descriptor.endpoint, &request);
            let _ = muxdock_session_runner::transport::request(
                &descriptor.endpoint,
                &RunnerRequest {
                    command: RunnerCommand::Stop,
                    ..request
                },
            );
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn seed_record(host: &mut HostService, project: &Path) {
    host.store.state.projects.insert(
        PROJECT.into(),
        ProjectDto {
            project_id: PROJECT.into(),
            name: PROJECT.into(),
            path: project.to_string_lossy().into_owned(),
            allowed_tools: vec![Tool::Claude],
            max_sessions: 4,
            max_sessions_per_participant: 4,
            draining: false,
        },
    );
    host.store.state.sessions.insert(
        SESSION.into(),
        SessionRecord {
            dto: SessionDto {
                session_id: SESSION.into(),
                project_id: PROJECT.into(),
                owner_id: "admin".into(),
                run_id: RUN.into(),
                title: "fixture".into(),
                tool: Tool::Claude,
                status: SessionStatus::Interrupted,
                controller_id: None,
                controller_connection_id: None,
                control_generation: 0,
                cols: 80,
                rows: 24,
                created_at_ms: now_ms(),
                native_session_id: None,
            },
            ipc_secret: SECRET.into(),
            runner_instance: None,
            boot_id: machine_boot_id(),
            stop_requested: false,
            start_requested: true,
        },
    );
}

fn peer(
    host: &mut HostService,
) -> Result<(String, tokio::sync::mpsc::Receiver<Outbound>), Box<dyn std::error::Error>> {
    let key = KeyPair::generate()?;
    let id = random_secret()?;
    let context = ChannelContext {
        connection_id: id.clone(),
        peer_nonce: random_secret()?,
        host_nonce: random_secret()?,
    };
    let channel = SecureChannel::new_host(&host.key, &key.public_key_hex(), &context)?;
    host.peers.insert(
        id.clone(),
        Peer {
            public_key: key.public_key_hex(),
            channel,
            authorization: Some(Authorization::Admin {
                actor: "admin".into(),
                expires_at_ms: now_ms() + 60_000,
            }),
            attached: BTreeMap::new(),
            connected_at_ms: now_ms(),
            hybrid: None,
        },
    );
    let (sender, receiver) = tokio::sync::mpsc::channel(32);
    host.outgoing = Some(sender);
    Ok((id, receiver))
}

fn api<T>(step: &str, result: Result<T, ApiError>) -> Result<T, Box<dyn std::error::Error>> {
    result.map_err(|error| format!("{step}: {:?}: {}", error.code, error.message).into())
}

async fn status(host: &mut HostService) -> Result<RunnerStatus, Box<dyn std::error::Error>> {
    match api(
        "inspect runner status",
        host.runner(SESSION, RunnerCommand::Status).await,
    )? {
        RunnerReply::Status { status } => Ok(status),
        _ => Err("runner did not report status".into()),
    }
}

async fn await_state(host: &mut HostService, expected: SessionStatus) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        host.poll_status().await;
        if host
            .store
            .state
            .sessions
            .get(SESSION)
            .is_some_and(|record| record.dto.status == expected)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("runner state deadline exceeded".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn await_output(host: &mut HostService, needle: &str) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = String::new();
    let mut raw = String::new();
    loop {
        if let RunnerReply::Events { events, .. } = api(
            "read PTY output",
            host.runner(
                SESSION,
                RunnerCommand::Read {
                    after_seq: 0,
                    max_bytes: 64 * 1024,
                },
            )
            .await,
        )? {
            raw = format!("{events:?}").chars().take(1024).collect();
            output = terminal_text(events);
            if output.contains(needle) {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            let entered =
                std::fs::read_to_string(host.config.allowed_roots[0].join("fixture-entered.txt"))
                    .ok();
            return Err(format!("runner output deadline for {needle}; screen={output:?}; raw={raw}; child={entered:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn terminal_text(events: Vec<muxdock_session_runner::protocol::RunnerEvent>) -> String {
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
    let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 }));
    for event in events {
        match event.event {
            TerminalEvent::Output { data } => parser.feed(&data),
            TerminalEvent::Resize { cols, rows } => {
                parser.sink_mut().resize(ScreenSize { cols, rows });
            }
        }
    }
    (0..parser.sink().size().rows)
        .map(|row| parser.sink().row_text(row))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn controller_restart_reattaches_ambiguous_run_without_relaunch_or_old_input() -> TestResult {
    let (mut fixture, mut first) = Fixture::start()?;
    await_state(&mut first, SessionStatus::Running).await?;
    await_output(&mut first, "host-recovery-ready").await?;
    let (connection, _receiver) = peer(&mut first)?;
    api(
        "assign first Host controller",
        first.assign_control(SESSION, Some(&connection)).await,
    )?;
    let before = status(&mut first).await?;
    let old_request = RunnerRequest {
        protocol_version: IPC_VERSION,
        run_id: RUN.into(),
        ipc_secret: SECRET.into(),
        host_generation: first.store.state.generation,
        command: RunnerCommand::Input {
            controller_generation: before.controller_generation,
            data: b"stale\r\n".to_vec(),
        },
    };
    drop(first);
    let mut second = HostService::open(&fixture.state)?;
    await_state(&mut second, SessionStatus::Running).await?;
    let after = status(&mut second).await?;
    assert_eq!(before.child_pid, after.child_pid);
    assert_eq!(before.instance_id, after.instance_id);
    assert!(after.host_generation > before.host_generation);
    assert_eq!(after.controller_generation, 0);
    let record = second
        .store
        .state
        .sessions
        .get(SESSION)
        .ok_or("missing session")?;
    assert!(record.dto.controller_id.is_none());
    assert!(record.dto.controller_connection_id.is_none());
    assert_eq!(record.dto.run_id, RUN);
    let descriptor = fixture.descriptor()?;
    assert!(matches!(
        muxdock_session_runner::transport::request(&descriptor.endpoint, &old_request)?,
        RunnerReply::Error { .. }
    ));
    let (connection, _receiver) = peer(&mut second)?;
    api(
        "assign restarted Host controller",
        second.assign_control(SESSION, Some(&connection)).await,
    )?;
    let current = status(&mut second).await?;
    api(
        "write through restarted Host",
        second
            .runner(
                SESSION,
                RunnerCommand::Input {
                    controller_generation: current.controller_generation,
                    data: b"after-restart\r\n".to_vec(),
                },
            )
            .await,
    )?;
    await_output(&mut second, "fixture:after-restart").await?;
    let record = second
        .store
        .state
        .sessions
        .get_mut(SESSION)
        .ok_or("missing session")?;
    record.stop_requested = true;
    record.dto.status = SessionStatus::Interrupted;
    second.store.save()?;
    await_state(&mut second, SessionStatus::Exited).await?;
    let _ = second.runner(SESSION, RunnerCommand::Shutdown).await;
    await_runner_exit(&mut fixture).await?;
    drop(second);
    drop(fixture);
    Ok(())
}

async fn await_runner_exit(fixture: &mut Fixture) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    while fixture.child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            return Err("fixture runner did not shut down".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

async fn finish_fixture(host: &mut HostService, fixture: &mut Fixture) -> TestResult {
    api(
        "stop owned fixture",
        host.runner(SESSION, RunnerCommand::Stop).await,
    )?;
    await_state(host, SessionStatus::Exited).await?;
    let _ = host.runner(SESSION, RunnerCommand::Shutdown).await;
    await_runner_exit(fixture).await
}

#[tokio::test]
async fn pending_start_controller_can_input_immediately_after_bind_without_renewal() -> TestResult {
    let (mut fixture, mut host) = Fixture::start_with_barrier(true)?;
    host.store
        .state
        .sessions
        .get_mut(SESSION)
        .ok_or("missing session")?
        .dto
        .status = SessionStatus::Starting;
    host.store.save()?;
    let (connection, _receiver) = peer(&mut host)?;
    assert!(fixture.descriptor().is_err());
    api(
        "reserve control before runner exists",
        host.assign_control(SESSION, Some(&connection)).await,
    )?;
    assert!(fixture.descriptor().is_err());
    assert!(!host.bound_runners.contains(RUN));
    let generation = host
        .store
        .state
        .sessions
        .get(SESSION)
        .ok_or("missing session")?
        .dto
        .control_generation;
    fixture.release_runner()?;
    await_state(&mut host, SessionStatus::Running).await?;
    assert_eq!(host.ticks, 0, "periodic renewal must not participate");
    assert_eq!(status(&mut host).await?.controller_generation, generation);
    api(
        "first input before periodic renewal",
        host.execute(
            &connection,
            muxdock_project_proto::api::Command::Input {
                session_id: SESSION.into(),
                run_id: RUN.into(),
                control_generation: generation,
                bytes: b"first-input\r\n".to_vec(),
            },
        )
        .await,
    )?;
    await_output(&mut host, "fixture:first-input").await?;
    finish_fixture(&mut host, &mut fixture).await?;
    drop(host);
    drop(fixture);
    Ok(())
}

#[tokio::test]
async fn pending_start_controller_expired_before_bind_receives_no_lease() -> TestResult {
    let (mut fixture, mut host) = Fixture::start_with_barrier(true)?;
    host.store
        .state
        .sessions
        .get_mut(SESSION)
        .ok_or("missing session")?
        .dto
        .status = SessionStatus::Starting;
    host.store.save()?;
    let (connection, _receiver) = peer(&mut host)?;
    api(
        "reserve expiring control before runner exists",
        host.assign_control(SESSION, Some(&connection)).await,
    )?;
    let generation = host
        .store
        .state
        .sessions
        .get(SESSION)
        .ok_or("missing session")?
        .dto
        .control_generation;
    host.peers
        .get_mut(&connection)
        .ok_or("missing peer")?
        .authorization = Some(Authorization::Admin {
        actor: "admin".into(),
        expires_at_ms: now_ms().saturating_sub(1),
    });
    fixture.release_runner()?;
    await_state(&mut host, SessionStatus::Running).await?;
    assert_eq!(host.ticks, 0);
    assert_eq!(status(&mut host).await?.controller_generation, 0);
    assert!(!host.controllers.contains_key(SESSION));
    let record = host
        .store
        .state
        .sessions
        .get(SESSION)
        .ok_or("missing session")?;
    assert!(record.dto.controller_id.is_none());
    assert!(record.dto.controller_connection_id.is_none());
    let result = host
        .runner(
            SESSION,
            RunnerCommand::Input {
                controller_generation: generation,
                data: b"must-not-run\r\n".to_vec(),
            },
        )
        .await;
    assert!(matches!(
        result,
        Err(ApiError {
            code: ErrorCode::Conflict,
            ..
        })
    ));
    finish_fixture(&mut host, &mut fixture).await?;
    drop(host);
    drop(fixture);
    Ok(())
}

#[test]
#[ignore = "owned runner child invoked by the real IPC recovery test"]
fn runner_fixture() -> TestResult {
    let Some(state) = std::env::var_os("MUXDOCK_HOST_RUNNER_FIXTURE") else {
        return Ok(());
    };
    if let Some(barrier) = std::env::var_os("MUXDOCK_HOST_RUNNER_BARRIER") {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !PathBuf::from(&barrier).is_file() {
            if Instant::now() >= deadline {
                return Err("fixture start barrier timed out".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    muxdock_session_runner::runtime::run(&PathBuf::from(state), RUN)?;
    Ok(())
}

#[test]
#[ignore = "owned PTY child invoked by the real IPC recovery test"]
fn pty_fixture() {
    if std::env::var("MUXDOCK_HOST_PTY_FIXTURE").as_deref() != Ok("1") {
        return;
    }
    if let Some(marker) = std::env::var_os("MUXDOCK_HOST_PTY_MARKER") {
        let _ = std::fs::write(marker, format!("entered pid {}", std::process::id()));
    }
    println!("host-recovery-ready");
    let _ = io::stdout().flush();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    while let Ok(line) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        println!("fixture:{line}");
        let _ = io::stdout().flush();
    }
}

#[tokio::test]
async fn runner_compresses_its_snapshot_and_keeps_it_compressed_after_exit() -> TestResult {
    use muxdock_session_runner::protocol::{COMPRESSED_SNAPSHOT_FILE, LEGACY_SNAPSHOT_FILE};
    let (mut fixture, mut host) = Fixture::start()?;
    await_state(&mut host, SessionStatus::Running).await?;
    await_output(&mut host, "host-recovery-ready").await?;
    let RunnerReply::CompressedSnapshot { snapshot } = api(
        "compressed snapshot",
        host.runner(SESSION, RunnerCommand::CompressedSnapshot)
            .await,
    )?
    else {
        return Err("runner did not compress its snapshot".into());
    };
    let RunnerReply::Snapshot { snapshot: legacy } = api(
        "legacy snapshot",
        host.runner(SESSION, RunnerCommand::Snapshot).await,
    )?
    else {
        return Err("runner dropped the legacy snapshot".into());
    };
    assert_eq!(snapshot.base_terminal_seq, legacy.base_terminal_seq.get());
    assert_eq!(snapshot.payload.decode()?, *legacy);
    let record = host
        .store
        .state
        .sessions
        .get(SESSION)
        .ok_or("missing session")?
        .clone();
    let (after, payload) = api("bootstrap", host.bootstrap(SESSION, RUN, &record).await)?;
    assert_eq!(after, snapshot.base_terminal_seq);
    assert_eq!(payload, snapshot.payload);
    finish_fixture(&mut host, &mut fixture).await?;
    let run = fixture.state.join("runs").join(RUN);
    let stored: muxdock_session_runner::protocol::CompressedSnapshot =
        serde_json::from_slice(&std::fs::read(run.join(COMPRESSED_SNAPSHOT_FILE))?)?;
    stored.payload.decode()?;
    assert!(!run.join(LEGACY_SNAPSHOT_FILE).exists());
    Ok(())
}
