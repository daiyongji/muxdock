//! Transcript lookup against temporary Claude / Codex directories.
#![allow(clippy::unwrap_used)]

use super::*;
use muxdock_session_runner::protocol::NativeTool;

const CLAUDE_ID: &str = "01234567-89ab-4cde-8f01-23456789abcd";
const CODEX_ID: &str = "0199aaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const PID: u32 = 4242;

/// A run directory, a project and an Agent config dir under one temp root.
struct Setup {
    _root: tempfile::TempDir,
    run_directory: PathBuf,
    project: PathBuf,
    agent_dir: PathBuf,
}

fn setup(tool: Tool, env_key: &str, descriptor: bool) -> Setup {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().to_path_buf();
    let run_directory = base.join("state").join("runs").join("run-1");
    let project = base.join("projects").join("orchard");
    let agent_dir = base.join("agent");
    std::fs::create_dir_all(&run_directory).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let config = RunnerConfig {
        session_id: "session-1".into(),
        run_id: "run-1".into(),
        project_id: "project-a".into(),
        project_path: project.clone(),
        program: "/usr/bin/true".into(),
        args: vec![],
        env: HashMap::from([(env_key.to_owned(), agent_dir.to_string_lossy().into_owned())]),
        cols: 80,
        rows: 24,
        ipc_secret: "0123456789abcdef0123456789abcdef".into(),
        native_session_id: None,
        native_tool: Some(match tool {
            Tool::Claude => NativeTool::ClaudeCode,
            Tool::Codex => NativeTool::Codex,
            Tool::OpenCode => NativeTool::OpenCode,
        }),
    };
    std::fs::write(
        run_directory.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    if descriptor {
        let descriptor = RunnerDescriptor {
            protocol_version: 1,
            run_id: "run-1".into(),
            session_id: "session-1".into(),
            project_id: "project-a".into(),
            instance_id: "instance".into(),
            boot_id: None,
            runner_pid: 1,
            child_pid: Some(PID),
            endpoint: "unused".into(),
        };
        std::fs::write(
            run_directory.join("descriptor.json"),
            serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();
    }
    Setup {
        _root: root,
        run_directory,
        project,
        agent_dir,
    }
}

fn job(setup: &Setup, tool: Tool, binding: Option<&str>) -> TranscriptJob {
    TranscriptJob {
        tool,
        session_id: "session-1".into(),
        binding: binding.map(str::to_owned),
        requested: None,
        run_directory: setup.run_directory.clone(),
        offset: 0,
        max_bytes: 0,
    }
}

/// No Host environment: the run's own configuration decides.
fn no_host_env(_: &str) -> Option<String> {
    None
}

fn write_claude(setup: &Setup, transcript: &[u8], status: &str) {
    let projects = setup
        .agent_dir
        .join("projects")
        .join(encode_project_path(&setup.project.to_string_lossy()));
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join(format!("{CLAUDE_ID}.jsonl")), transcript).unwrap();
    let sessions = setup.agent_dir.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join(format!("{PID}.json")),
        format!(r#"{{"pid":{PID},"sessionId":"{CLAUDE_ID}","status":"{status}","updatedAt":1}}"#),
    )
    .unwrap();
}

fn bytes_of(read: &TranscriptReadDto) -> (u64, Vec<u8>) {
    let TranscriptReadDto::Bytes {
        file_len,
        bytes_b64,
    } = read
    else {
        unreachable!("expected bytes, got {read:?}")
    };
    (
        *file_len,
        TranscriptReadDto::decode_bytes(bytes_b64).unwrap(),
    )
}

#[test]
fn claude_transcript_and_status_follow_the_runs_config_dir() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    write_claude(&setup, b"{\"a\":1}\n{\"b\":2}\n", "busy");
    let rollouts = RolloutCache::default();

    let status = answer(
        &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
        &rollouts,
        no_host_env,
    );
    assert_eq!(status.status, Some(AgentStatusDto::Busy));
    assert_eq!(bytes_of(&status.read), (16, Vec::new()));

    let mut range = job(&setup, Tool::Claude, Some(CLAUDE_ID));
    range.requested = Some(CLAUDE_ID.into());
    range.offset = 8;
    range.max_bytes = 4;
    let read = answer(&range, &rollouts, no_host_env);
    assert_eq!(bytes_of(&read.read), (16, b"{\"b\"".to_vec()));

    range.offset = 99;
    let past_end = answer(&range, &rollouts, no_host_env);
    assert_eq!(bytes_of(&past_end.read), (16, Vec::new()));
}

#[test]
fn claude_manifest_states_map_to_agent_status() {
    for (manifest, expected) in [
        ("idle", Some(AgentStatusDto::Idle)),
        ("waiting", Some(AgentStatusDto::Waiting)),
        ("busy", Some(AgentStatusDto::Busy)),
        ("something-new", None),
    ] {
        let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
        write_claude(&setup, b"x\n", manifest);
        let answer = answer(
            &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
            &RolloutCache::default(),
            no_host_env,
        );
        assert_eq!(answer.status, expected, "{manifest}");
    }
}

#[test]
fn a_run_without_a_runner_descriptor_has_no_status_but_reads() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", false);
    write_claude(&setup, b"x\n", "idle");
    let answer = answer(
        &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
        &RolloutCache::default(),
        no_host_env,
    );
    assert_eq!(answer.status, None);
    assert_eq!(bytes_of(&answer.read), (2, Vec::new()));
}

#[test]
fn binding_checks_come_before_any_read() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    write_claude(&setup, b"x\n", "idle");
    let rollouts = RolloutCache::default();

    let mut moved = job(&setup, Tool::Claude, Some(CLAUDE_ID));
    moved.requested = Some("another-id".into());
    moved.max_bytes = 64;
    let moved = answer(&moved, &rollouts, no_host_env);
    assert_eq!(moved.read, TranscriptReadDto::BindingChanged);
    // The Agent's status is still reported.
    assert_eq!(moved.status, Some(AgentStatusDto::Idle));

    let unbound = answer(&job(&setup, Tool::Claude, None), &rollouts, no_host_env);
    assert_eq!(unbound.read, TranscriptReadDto::Unbound);
    assert_eq!(unbound.status, Some(AgentStatusDto::Idle));
}

#[test]
fn a_transcript_not_written_yet_is_missing() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    let answer = answer(
        &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
        &RolloutCache::default(),
        no_host_env,
    );
    assert_eq!(answer.read, TranscriptReadDto::Missing);
    assert_eq!(answer.status, None);
}

#[test]
fn an_id_that_is_not_a_file_name_is_refused() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    for id in ["../../etc/passwd", "a/b", ".hidden", ""] {
        let answer = answer(
            &job(&setup, Tool::Claude, Some(id)),
            &RolloutCache::default(),
            no_host_env,
        );
        assert!(
            matches!(answer.read, TranscriptReadDto::Failed { .. }),
            "{id}: {:?}",
            answer.read
        );
    }
}

#[test]
fn a_missing_run_config_fails_the_read() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    std::fs::remove_file(setup.run_directory.join("config.json")).unwrap();
    let answer = answer(
        &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
        &RolloutCache::default(),
        no_host_env,
    );
    assert!(matches!(answer.read, TranscriptReadDto::Failed { .. }));
    assert_eq!(answer.status, None);
}

#[test]
fn codex_rollouts_are_found_by_thread_id_and_remembered() {
    let setup = setup(Tool::Codex, "CODEX_HOME", true);
    let rollouts = RolloutCache::default();
    let mut request = job(&setup, Tool::Codex, Some(CODEX_ID));
    request.requested = Some(CODEX_ID.into());
    request.max_bytes = 1024;
    assert_eq!(
        answer(&request, &rollouts, no_host_env).read,
        TranscriptReadDto::Missing
    );

    let day = setup
        .agent_dir
        .join("sessions")
        .join("2026")
        .join("12")
        .join("09");
    std::fs::create_dir_all(&day).unwrap();
    let rollout = day.join(format!("rollout-2026-12-09T10-00-00-{CODEX_ID}.jsonl"));
    std::fs::write(&rollout, b"{\"type\":\"session_meta\"}\n").unwrap();
    let found = answer(&request, &rollouts, no_host_env);
    assert_eq!(found.status, None, "Codex reports no status");
    assert_eq!(
        bytes_of(&found.read),
        (24, b"{\"type\":\"session_meta\"}\n".to_vec())
    );
    let cached: Vec<_> = rollouts.0.lock_or_recover().values().cloned().collect();
    assert_eq!(cached, vec![rollout.clone()]);

    // A rollout that went away is forgotten, not served from the cache.
    std::fs::remove_file(&rollout).unwrap();
    assert_eq!(
        answer(&request, &rollouts, no_host_env).read,
        TranscriptReadDto::Missing
    );
    assert!(rollouts.0.lock_or_recover().is_empty());
}

#[test]
fn opencode_has_no_transcript() {
    assert_eq!(transcript_binding(Tool::OpenCode, Some("ses_1")), None);
    assert_eq!(
        transcript_binding(Tool::Claude, Some(CLAUDE_ID)).as_deref(),
        Some(CLAUDE_ID)
    );
    assert_eq!(transcript_binding(Tool::Codex, None), None);
}

#[test]
fn agent_dirs_use_the_override_then_home() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    assert_eq!(
        agent_dir(
            env(&[
                ("CLAUDE_CONFIG_DIR", "/srv/claude"),
                ("HOME", "/home/carol")
            ]),
            "CLAUDE_CONFIG_DIR",
            ".claude"
        ),
        Some(PathBuf::from("/srv/claude"))
    );
    assert_eq!(
        agent_dir(env(&[("HOME", "/home/carol")]), "CODEX_HOME", ".codex"),
        Some(PathBuf::from("/home/carol").join(".codex"))
    );
    assert_eq!(agent_dir(env(&[]), "CODEX_HOME", ".codex"), None);
}

#[test]
fn the_runs_environment_wins_over_the_hosts() {
    let setup = setup(Tool::Claude, "CLAUDE_CONFIG_DIR", true);
    write_claude(&setup, b"x\n", "waiting");
    let host = |name: &str| (name == "CLAUDE_CONFIG_DIR").then(|| "/nonexistent".to_owned());
    let answer = answer(
        &job(&setup, Tool::Claude, Some(CLAUDE_ID)),
        &RolloutCache::default(),
        host,
    );
    assert_eq!(answer.status, Some(AgentStatusDto::Waiting));
    assert_eq!(bytes_of(&answer.read).0, 2);
}
