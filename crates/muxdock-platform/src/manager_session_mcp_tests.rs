use super::*;
use muxdock_core::manager_session::ManagerSessionId;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    directory: tempfile::TempDir,
    registry: PathBuf,
    executable: PathBuf,
    manager_id: ManagerId,
    session: ManagerSessionRef,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let registry = directory.path().join("registry & 空间");
        fs::create_dir(&registry)?;
        let executable = directory.path().join("host & 程序.exe");
        fs::write(&executable, b"only a path fixture; never executed")?;
        Ok(Self {
            directory,
            registry: fs::canonicalize(registry)?,
            executable,
            manager_id: ManagerId::new("manager-mcp-config".into())?,
            session: ManagerSessionRef {
                session_id: ManagerSessionId("logical / label does not become a path".into()),
                launch_id: "original-launch".into(),
                native_session_id: "12345678-1234-4234-8234-123456789abc".into(),
                control_generation: 0,
            },
        })
    }
    fn configure(&self, command: &mut SpawnConfig) -> Result<PathBuf, DispatchError> {
        configure(
            command,
            &self.registry,
            &self.manager_id,
            &self.session,
            &self.executable,
        )
    }
}
fn command() -> SpawnConfig {
    SpawnConfig {
        program: "not executed in configuration tests".into(),
        args: vec!["--verbose".into()],
        env: std::collections::HashMap::from([("PRESERVED".into(), "unchanged".into())]),
        ..SpawnConfig::default()
    }
}

#[test]
fn manager_session_mcp_config_adds_exact_fixed_scope_without_prompts_or_global_changes()
-> TestResult {
    let f = Fixture::new()?;
    let mut command = command();
    let original_env = command.env.clone();
    let path = f.configure(&mut command)?;
    let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(
        value,
        json!({"mcpServers":{"muxdock-manager":{
            "type":"stdio",
            "command":path_text(&launch_path(&fs::canonicalize(&f.executable)?))?,
            "args":["--manager-planning-mcp","--manager-registry",f.registry.to_str(),
                    "--manager-id",f.manager_id.as_str()]
        }}})
    );
    assert_eq!(
        command.args,
        vec![
            "--verbose".to_owned(),
            "--mcp-config".into(),
            path_text(&launch_path(&path))?
        ]
    );
    assert_eq!(command.env, original_env);
    assert!(command.cwd.is_none());
    assert_eq!(
        path.parent()
            .and_then(Path::file_name)
            .and_then(|v| v.to_str()),
        Some(f.session.native_session_id.as_str())
    );
    let identity: Value = serde_json::from_slice(&fs::read(path.with_file_name("identity.json"))?)?;
    assert_eq!(identity["session"], serde_json::to_value(&f.session)?);
    assert_eq!(identity["manager_id"], serde_json::to_value(&f.manager_id)?);
    assert!(!f.directory.path().join(".mcp.json").exists());
    assert!(!f.directory.path().join(".claude").exists());
    Ok(())
}

#[test]
fn manager_session_mcp_config_rejects_conflicting_identity_and_resume_before_artifacts()
-> TestResult {
    let f = Fixture::new()?;
    for flag in [
        "--session-id",
        "--session-id=other",
        "--mcp-config",
        "--mcp-config=other",
        "--strict-mcp-config",
        "--resume",
        "--continue",
        "-r",
        "-c",
        "--last",
        "--fork-session",
    ] {
        let mut command = command();
        command.args.push(flag.into());
        let before = command.args.clone();
        assert!(f.configure(&mut command).is_err(), "accepted {flag}");
        assert_eq!(command.args, before);
        assert!(!f.registry.join("native-manager").exists());
    }
    Ok(())
}

#[test]
fn manager_session_mcp_config_validates_paths_and_generation_before_creating_files() -> TestResult {
    let f = Fixture::new()?;
    for path in [
        PathBuf::from("relative.exe"),
        f.registry.join("missing.exe"),
        f.registry.clone(),
    ] {
        let mut command = command();
        assert!(configure(&mut command, &f.registry, &f.manager_id, &f.session, &path).is_err());
        assert_eq!(command.args, vec!["--verbose"]);
    }
    let mut session = f.session.clone();
    session.control_generation = 1;
    assert!(
        configure(
            &mut command(),
            &f.registry,
            &f.manager_id,
            &session,
            &f.executable
        )
        .is_err()
    );
    session.control_generation = 0;
    session.native_session_id = "../escape".into();
    assert!(
        configure(
            &mut command(),
            &f.registry,
            &f.manager_id,
            &session,
            &f.executable
        )
        .is_err()
    );
    // Windows verbatim PathBuf::push normalizes parent components. Start
    // from the ordinary spelling so this is actually a noncanonical input.
    let alias = launch_path(&f.registry).join("..").join("registry & 空间");
    assert_ne!(alias, f.registry);
    assert!(
        alias
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    );
    assert!(
        configure(
            &mut command(),
            &alias,
            &f.manager_id,
            &f.session,
            &f.executable
        )
        .is_err()
    );
    assert!(!f.registry.join("native-manager").exists());
    Ok(())
}

#[test]
fn manager_session_mcp_config_collision_or_non_directory_never_overwrites_or_changes_args()
-> TestResult {
    let f = Fixture::new()?;
    let path = f.configure(&mut command())?;
    let before = fs::read(&path)?;
    let mut retry = command();
    assert!(f.configure(&mut retry).is_err());
    assert_eq!(retry.args, vec!["--verbose"]);
    assert_eq!(fs::read(&path)?, before);
    let blocked = Fixture::new()?;
    let parent = blocked.registry.join("native-manager");
    fs::write(&parent, b"existing unrelated file")?;
    assert!(blocked.configure(&mut command()).is_err());
    assert_eq!(fs::read(parent)?, b"existing unrelated file");
    Ok(())
}
