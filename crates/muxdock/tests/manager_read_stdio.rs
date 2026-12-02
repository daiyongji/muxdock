//! Real binary stdio admission tests. Fixtures contain synthetic ledger facts;
//! no Agent, PTY, existing Manager, GUI, or native runtime is created or attached.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use muxdock_core::manager::{
    Agent, Change, DecisionRequest, Delivery, EventId, ExecutionHost, GoalId, LocationSnapshot,
    OperationId, RunId, RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    RunReceiptKind, receipt_notification_id,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const MODE: &str = "--manager-read-mcp";
const CHILD_DEADLINE: Duration = Duration::from_secs(10);
const MAX_CAPTURE_BYTES: u64 = 3 * 1024 * 1024;

#[path = "manager_read_stdio/collection.rs"]
mod collection;

#[path = "manager_read_stdio/planning.rs"]
mod planning;

struct Fixture {
    temporary: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let project = temporary.path().join("synthetic project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(temporary.path().join("registry 中文 space"));
        let manager = store.create(ManagerSettings {
            name: "stdio fixture".into(),
            workspace: temporary.path().join("manager docs"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "fixture".into(),
                target: ProjectTargetSpec::Local,
                path: project.to_string_lossy().into(),
            }],
        };
        store.revise(
            manager.id(),
            0,
            &[WorkspaceChange::LinkProject {
                project_id: "project".into(),
                agent: None,
            }],
            &catalog,
        )?;
        let fixture = Self {
            temporary,
            store,
            id: manager.id().clone(),
        };
        fixture.seed_run(&project)?;
        fixture.seed_messages()?;
        Ok(fixture)
    }

    fn seed_run(&self, project: &Path) -> TestResult {
        self.commit(
            "setup",
            vec![
                Change::CreateGoal {
                    id: GoalId("goal".into()),
                    objective: "synthetic goal".into(),
                    acceptance: "read only".into(),
                },
                Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: Some(GoalId("goal".into())),
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture task".into(),
                        scope: "own fixture".into(),
                        acceptance: "no mutation".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: RunId("run".into()),
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    location: LocationSnapshot {
                        location_id: "original".into(),
                        version: 1,
                        host: ExecutionHost::Local,
                        directory: project.to_string_lossy().into(),
                    },
                    session: SessionSnapshot {
                        agent: Agent::ClaudeCode,
                        launch_id: "fixture-launch".into(),
                        native_session_id: Some("fixture-native".into()),
                    },
                    input: "persisted fixture input".into(),
                }),
                Change::RecordDelivery {
                    run_id: RunId("run".into()),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: RunId("run".into()),
                    delivery: Delivery::Sent,
                },
            ],
        )?;
        Ok(())
    }

    fn seed_messages(&self) -> TestResult {
        let reference = RunRef {
            run_id: RunId("run".into()),
            task_revision: 1,
            launch_id: "fixture-launch".into(),
        };
        let source = EventId("fixture-started".into());
        self.commit(
            &source.0,
            vec![Change::Started {
                run: reference.clone(),
            }],
        )?;
        let attribution = MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(reference),
        };
        self.commit(
            "messages",
            vec![
                Change::Message(MessageEvent::Append(MessageDraft {
                    id: receipt_notification_id(&source),
                    attribution: attribution.clone(),
                    direction: MessageDirection::Inbox,
                    kind: MessageKind::RunReceiptNotification {
                        receipt_source: source,
                        kind: RunReceiptKind::Started,
                    },
                    body: RunReceiptKind::Started.notification_body().into(),
                })),
                Change::Message(MessageEvent::Append(MessageDraft {
                    id: MessageId("processed".into()),
                    attribution,
                    direction: MessageDirection::Inbox,
                    kind: MessageKind::Question,
                    body: "already processed fixture question".into(),
                })),
            ],
        )?;
        let saved = self.store.load(&self.id)?;
        let processed =
            saved.ledger().messages().messages()[&MessageId("processed".into())].reference();
        self.commit(
            "resolve",
            vec![Change::Message(MessageEvent::ResolveInbox {
                messages: vec![processed],
            })],
        )?;
        Ok(())
    }

    fn commit(&self, event: &str, changes: Vec<Change>) -> TestResult {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(event.into()),
                operation_id: OperationId(format!("operation-{event}")),
                expected_revision: saved.ledger().revision(),
                rationale: "synthetic stdio fixture facts".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn arguments(&self) -> Vec<OsString> {
        arguments(self.store.root(), self.id.as_str())
    }
}

fn arguments(root: &Path, manager: &str) -> Vec<OsString> {
    vec![
        MODE.into(),
        "--manager-registry".into(),
        root.as_os_str().to_owned(),
        "--manager-id".into(),
        manager.into(),
    ]
}

#[derive(Debug, PartialEq, Eq)]
enum SavedNode {
    Directory {
        modified: SystemTime,
    },
    File {
        contents: Vec<u8>,
        modified: SystemTime,
        readonly: bool,
    },
}
fn registry_snapshot(root: &Path) -> io::Result<BTreeMap<PathBuf, SavedNode>> {
    fn visit(
        root: &Path,
        path: &Path,
        result: &mut BTreeMap<PathBuf, SavedNode>,
    ) -> io::Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        let relative = path
            .strip_prefix(root)
            .map_err(io::Error::other)?
            .to_owned();
        if metadata.is_dir() {
            result.insert(
                relative,
                SavedNode::Directory {
                    modified: metadata.modified()?,
                },
            );
            for entry in fs::read_dir(path)? {
                visit(root, &entry?.path(), result)?;
            }
        } else if metadata.is_file() {
            result.insert(
                relative,
                SavedNode::File {
                    contents: fs::read(path)?,
                    modified: metadata.modified()?,
                    readonly: metadata.permissions().readonly(),
                },
            );
        } else {
            return Err(io::Error::other("unexpected registry fixture object"));
        }
        Ok(())
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result)?;
    Ok(result)
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
enum PipeResult {
    Input(io::Result<()>),
    Stdout(io::Result<Vec<u8>>),
    Stderr(io::Result<Vec<u8>>),
}
fn bounded_capture(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_CAPTURE_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(io::Error::other)? > MAX_CAPTURE_BYTES {
        return Err(io::Error::other(
            "stdio fixture output exceeded its capture bound",
        ));
    }
    Ok(bytes)
}

fn run_case(
    cwd: &Path,
    args: &[OsString],
    input: &[u8],
) -> Result<Captured, Box<dyn std::error::Error>> {
    if input.len() > 4096 {
        return Err("stdio fixture input exceeded its bounded scenario".into());
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_muxdock"));
    command
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    muxdock_platform::configure_background_command(&mut command);
    let mut child = OwnedChild(command.spawn()?);
    let stdin = child.0.stdin.take().ok_or("missing child stdin")?;
    let stdout = child.0.stdout.take().ok_or("missing child stdout")?;
    let stderr = child.0.stderr.take().ok_or("missing child stderr")?;
    let (sender, receiver) = mpsc::channel();
    let input = input.to_vec();
    let send = sender.clone();
    let _input_worker = std::thread::spawn(move || {
        let mut stdin = stdin;
        let result = stdin.write_all(&input).and_then(|()| stdin.flush());
        drop(stdin);
        let _ = send.send(PipeResult::Input(result));
    });
    let send = sender.clone();
    let _stdout_worker = std::thread::spawn(move || {
        let _ = send.send(PipeResult::Stdout(bounded_capture(stdout)));
    });
    let _stderr_worker = std::thread::spawn(move || {
        let _ = sender.send(PipeResult::Stderr(bounded_capture(stderr)));
    });
    let deadline = Instant::now() + CHILD_DEADLINE;
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err("owned read-MCP child did not exit before the fixture deadline".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut stdout = None;
    let mut stderr = None;
    for _ in 0..3 {
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))? {
            PipeResult::Input(result) => result?,
            PipeResult::Stdout(result) => stdout = Some(result?),
            PipeResult::Stderr(result) => stderr = Some(result?),
        }
    }
    Ok(Captured {
        status,
        stdout: stdout.ok_or("missing stdout capture")?,
        stderr: stderr.ok_or("missing stderr capture")?,
    })
}

#[test]
fn manager_read_stdio_real_binary_exposes_only_read_tools_and_keeps_registry_unchanged()
-> TestResult {
    let fixture = Fixture::new()?;
    let saved = fixture.store.load(&fixture.id)?;
    let before = registry_snapshot(fixture.store.root())?;
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"muxdock-fixture","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"manager_read","arguments":{"view":"overview"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"manager_dispatch","arguments":{"evidence":"never authority"}}}),
    ];
    let mut input = Vec::new();
    for request in requests {
        serde_json::to_writer(&mut input, &request)?;
        input.push(b'\n');
    }
    let result = run_case(fixture.temporary.path(), &fixture.arguments(), &input)?;
    assert!(
        result.status.success(),
        "read-MCP exit: {:?}; stderr: {}",
        result.status.code(),
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8(result.stdout)?;
    let responses = stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        responses.len(),
        4,
        "stdout must contain only the four JSON-RPC replies"
    );
    for (index, response) in responses.iter().enumerate() {
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], u64::try_from(index)? + 1);
    }
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25");
    let tools = responses[1]["result"]["tools"]
        .as_array()
        .ok_or("tools list missing")?;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "manager_read");
    assert_eq!(responses[2]["result"]["isError"], false);
    let text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .ok_or("overview text missing")?;
    let view: Value = serde_json::from_str(text)?;
    assert_eq!(view["view_version"], 1);
    assert_eq!(view["snapshot_only"], true);
    assert_eq!(view["config_revision"], saved.revision());
    assert_eq!(view["ledger_revision"], saved.ledger().revision());
    assert_eq!(view["data"]["manager_id"], fixture.id.as_str());
    assert_eq!(view["data"]["goals"], 1);
    assert_eq!(view["data"]["tasks"], 1);
    assert_eq!(view["data"]["runs"], 1);
    assert_eq!(view["data"]["messages"], 2);
    assert_eq!(view["data"]["pending_inbox"], 1);
    assert_eq!(responses[3]["error"]["code"], -32602);
    assert_eq!(responses[3]["error"]["message"], "Unknown tool");
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    assert_eq!(fixture.store.load(&fixture.id)?, saved);
    Ok(())
}

#[test]
fn manager_read_stdio_invalid_cli_exits_without_gui_or_creating_storage() -> TestResult {
    let fixture = Fixture::new()?;
    let before = registry_snapshot(fixture.store.root())?;
    let missing = fixture.temporary.path().join("missing registry");
    let file = fixture.temporary.path().join("registry-file");
    fs::write(&file, b"unchanged fixture file")?;
    let mut cases = vec![
        vec![MODE.into()],
        fixture.arguments()[1..].to_vec(),
        arguments(Path::new("relative-registry"), fixture.id.as_str()),
        arguments(&missing, fixture.id.as_str()),
        arguments(&file, fixture.id.as_str()),
        arguments(fixture.store.root(), "../manager-escape"),
        arguments(fixture.store.root(), "manager-missing"),
        vec!["--manager-read-mcp=true".into()],
    ];
    for extra in [
        MODE,
        "--computer-use-mcp",
        "--manager-session-probe",
        "--unexpected",
    ] {
        let mut args = fixture.arguments();
        args.push(extra.into());
        cases.push(args);
    }
    for (index, args) in cases.iter().enumerate() {
        let result = run_case(fixture.temporary.path(), args, &[])?;
        assert_eq!(result.status.code(), Some(2), "invalid CLI case {index}");
        assert!(
            result.stdout.is_empty(),
            "invalid CLI case {index} wrote non-protocol stdout"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("[manager-mcp]"),
            "case {index} did not report a CLI admission error"
        );
        assert!(
            !missing.exists(),
            "invalid CLI case {index} created the absent registry"
        );
        assert_eq!(
            registry_snapshot(fixture.store.root())?,
            before,
            "case {index} changed fixture registry"
        );
    }
    assert_eq!(fs::read(file)?, b"unchanged fixture file");
    Ok(())
}
