use super::*;
use crate::manager_receipts::{NativeReceipt, ReceiptPayload, run_inbox_path};
use crate::manager_store::ManagerStoreError;
use muxdock_core::manager::{
    Delivery, LocationSnapshot, Run, RunId, RunRef, RunRequest, TaskId, TaskSpec,
};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{CATALOG_VERSION, ProjectSpec};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[path = "manager_claude_hooks_tests.rs"]
mod hooks_tests;

#[path = "manager_receipt_location_tests.rs"]
mod receipt_location_tests;

#[path = "manager_receipts_recovery_tests.rs"]
mod receipt_recovery_tests;

#[path = "manager_worker_native_tests.rs"]
mod worker_protocol_tests;

#[path = "manager_native_admission_tests.rs"]
mod admission_tests;

#[path = "manager_native_input_lock_tests.rs"]
mod input_lock_tests;

#[cfg(windows)]
#[path = "manager_intent_native_tests.rs"]
mod intent_tests;

#[cfg(windows)]
#[path = "manager_directory_native_tests.rs"]
mod directory_tests;

#[cfg(windows)]
#[path = "manager_claude_editor_tests.rs"]
mod editor_tests;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_input("fixture-task")
    }
    fn with_input(input: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "native fixture".into(),
            workspace: dir.path().join("manager"),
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
        let session = fresh_claude_session();
        let target = DispatchTarget {
            manager_id: manager.id().clone(),
            configuration_revision: 1,
            run: RunRef {
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: session.launch_id.clone(),
            },
        };
        let fixture = Self {
            dir,
            store,
            target,
            catalog,
        };
        fixture.commit(vec![
            Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "own directory".into(),
                    acceptance: "observed bytes".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: fixture.target.run.run_id.clone(),
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "original".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: project.to_string_lossy().into(),
                },
                session,
                input: input.into(),
            }),
        ])?;
        Ok(fixture)
    }
    fn commit(&self, changes: Vec<Change>) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.target.manager_id)?;
        let event = generate_catalog_id("fixture");
        self.store.transact(
            &self.target.manager_id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(event.clone()),
                operation_id: OperationId(event),
                expected_revision: saved.ledger().revision(),
                rationale: "test host observation".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn run(&self) -> Result<Run, ManagerStoreError> {
        Ok(
            self.store.load(&self.target.manager_id)?.ledger().runs()[&self.target.run.run_id]
                .clone(),
        )
    }
    fn inbox(&self) -> Result<NativeReceiptInbox, ManagerStoreError> {
        NativeReceiptInbox::create(
            &self.dir.path().join("receipts"),
            &self.target,
            &self.run()?,
        )
    }
    fn receipt(&self, sequence: u32) -> NativeReceipt {
        NativeReceipt {
            version: 1,
            manager_id: self.target.manager_id.clone(),
            task_id: TaskId("task".into()),
            run: self.target.run.clone(),
            event_id: format!("worker-{sequence}"),
            sequence,
            payload: if sequence == 1 {
                ReceiptPayload::Started
            } else {
                ReceiptPayload::Result {
                    report: "青42🙂; artifact independently unverified".into(),
                }
            },
        }
    }
    fn sent(&self) -> Result<(), ManagerStoreError> {
        self.commit(vec![
            Change::RecordDelivery {
                run_id: self.target.run.run_id.clone(),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: self.target.run.run_id.clone(),
                delivery: Delivery::Sent,
            },
        ])
    }
    fn failed_launch(&self) -> Result<LocalClaudeSession, DispatchError> {
        LocalClaudeSession::open_with_command(
            &self.store,
            &self.target,
            &self.catalog,
            &self.dir.path().join("receipts"),
            PtySize::default(),
            SpawnConfig {
                program: self
                    .dir
                    .path()
                    .join("does-not-exist.exe")
                    .to_string_lossy()
                    .into(),
                ..SpawnConfig::default()
            },
            self.dir.path(),
        )
    }
}

fn publish(inbox: &NativeReceiptInbox, receipt: &NativeReceipt) -> TestResult {
    let path = inbox
        .directory()
        .join(format!("{:08}.json", receipt.sequence));
    let temp = inbox.directory().join("publishing.tmp");
    fs::write(&temp, serde_json::to_vec(receipt)?)?;
    fs::rename(temp, path)?;
    Ok(())
}

#[test]
fn manager_native_failed_launch_retains_directory_and_rejects_older_formats() -> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let run = f.run()?;
    assert!(run.native_launch_attempted);
    assert_eq!(
        run.local_directory.as_ref(),
        Some(VerifiedLocalDirectory::capture(Path::new(&run.location.directory))?.identity())
    );
    assert!(f.failed_launch().is_err());
    assert_eq!(f.run()?.local_directory, run.local_directory);
    let saved = f.store.load(&f.target.manager_id)?;
    let mut ledger = serde_json::to_value(saved.ledger())?;
    assert_eq!(ledger["version"], 12);
    for old_version in 1..=11 {
        ledger["version"] = old_version.into();
        assert!(
            serde_json::from_value::<muxdock_core::manager::ManagerLedger>(ledger.clone()).is_err()
        );
    }
    let launch = saved
        .ledger()
        .history()
        .last()
        .ok_or("launch history missing")?
        .clone();
    let mut replay = launch.clone();
    replay.operation_id = OperationId("different-operation".into());
    replay.expected_revision = 0;
    let receipt = f.store.transact(&f.target.manager_id, 0, replay)?;
    assert_eq!(receipt.source_event, launch.source_event);
    assert_eq!(
        f.store.load(&f.target.manager_id)?.ledger().revision(),
        saved.ledger().revision()
    );
    Ok(())
}

#[test]
fn manager_native_changed_location_or_membership_blocks_before_launch() -> TestResult {
    let mut f = Fixture::new()?;
    f.catalog.projects[0].path = f.dir.path().to_string_lossy().into();
    assert!(f.failed_launch().is_err());
    assert!(!f.run()?.native_launch_attempted);
    f.catalog.projects[0].path = f.run()?.location.directory;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    f.target.configuration_revision = 2;
    assert!(f.failed_launch().is_err());
    assert!(!f.run()?.native_launch_attempted);
    Ok(())
}

#[test]
fn manager_native_receipts_wait_for_sequence_persist_replay_and_do_not_stop() -> TestResult {
    let f = Fixture::new()?;
    let inbox = f.inbox()?;
    f.sent()?;
    publish(&inbox, &f.receipt(2))?;
    assert_eq!(inbox.collect(&f.store)?, 0);
    publish(&inbox, &f.receipt(1))?;
    assert_eq!(inbox.collect(&f.store)?, 2);
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(f.run()?.started);
    assert!(f.run()?.report.is_some());
    assert!(f.run()?.stopped_evidence.is_none());
    assert_eq!(inbox.collect(&f.store)?, 0);
    assert_eq!(
        f.store.load(&f.target.manager_id)?.ledger().revision(),
        saved.ledger().revision()
    );
    let mut changed = f.receipt(1);
    changed.event_id = "changed".into();
    fs::write(
        inbox.directory().join("00000001.json"),
        serde_json::to_vec(&changed)?,
    )?;
    assert!(inbox.collect(&f.store).is_err());
    assert_eq!(
        f.store.load(&f.target.manager_id)?.ledger().revision(),
        saved.ledger().revision()
    );
    Ok(())
}

#[test]
fn manager_native_receipts_reject_wrong_identity_partial_oversize_and_stop_assertions() -> TestResult
{
    let f = Fixture::new()?;
    let inbox = f.inbox()?;
    f.sent()?;
    let path = inbox.directory().join("00000001.json");
    let good = serde_json::to_value(f.receipt(1))?;
    for (key, value) in [
        ("version", serde_json::json!(9)),
        ("task_id", serde_json::json!("other")),
        ("sequence", serde_json::json!(2)),
        ("manager_id", serde_json::json!("manager-foreign")),
        (
            "run",
            serde_json::json!({"run_id":"run", "task_revision":1, "launch_id":"foreign"}),
        ),
        (
            "payload",
            serde_json::json!({"kind":"stopped", "evidence":"model says stopped"}),
        ),
    ] {
        let mut wrong = good.clone();
        wrong[key] = value;
        fs::write(&path, serde_json::to_vec(&wrong)?)?;
        assert!(inbox.collect(&f.store).is_err(), "accepted {key}");
    }
    fs::write(&path, b"{\"version\":1")?;
    assert!(inbox.collect(&f.store).is_err());
    fs::write(
        &path,
        vec![b' '; crate::manager_receipts::MAX_RECEIPT_BYTES + 1],
    )?;
    assert!(inbox.collect(&f.store).is_err());
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert!(inbox.collect(&f.store).is_err());
    fs::remove_dir(&path)?;
    fs::write(
        inbox.directory().join("00000001.tmp"),
        serde_json::to_vec(&good)?,
    )?;
    assert_eq!(inbox.collect(&f.store)?, 0);
    assert!(!f.run()?.started);
    Ok(())
}

#[test]
fn manager_native_original_inbox_survives_unlink_and_current_catalog_move() -> TestResult {
    let mut f = Fixture::new()?;
    let inbox = f.inbox()?;
    f.sent()?;
    f.catalog.projects[0].path = f.dir.path().to_string_lossy().into();
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    publish(&inbox, &f.receipt(1))?;
    publish(&inbox, &f.receipt(2))?;
    assert_eq!(inbox.collect(&f.store)?, 2);
    assert!(f.run()?.report.is_some());
    assert!(
        f.inbox().is_err(),
        "old inbox must not be silently recreated"
    );
    fs::write(inbox.directory().join("identity.json"), b"{}")?;
    assert!(inbox.collect(&f.store).is_err());
    Ok(())
}

#[cfg(windows)]
fn open_owned_fixture(f: &Fixture) -> Result<LocalClaudeSession, Box<dyn std::error::Error>> {
    open_owned_fixture_traced(f, false)
}

#[cfg(windows)]
fn open_owned_fixture_traced(
    f: &Fixture,
    trace: bool,
) -> Result<LocalClaudeSession, Box<dyn std::error::Error>> {
    let config = f.dir.path().join("native-config");
    fs::create_dir_all(config.join("sessions"))?;
    let script = f.dir.path().join("owned-fixture.ps1");
    fs::write(
        &script,
        r#"
$ErrorActionPreference = 'Stop'
function Fixture-Stage($stage) {
    if (-not $env:FIXTURE_TRACE_ROOT) { return }
    $count = if ($null -eq $line) { 0 } else { [Text.Encoding]::UTF8.GetByteCount($line) }
    $trace = @{version=1;stage=$stage;input_bytes=$count;input_null=($null -eq $line);at_ms=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()}
    $path = Join-Path $env:FIXTURE_TRACE_ROOT ('trace-' + $stage + '.json')
    [IO.File]::WriteAllText(($path + '.tmp'), ($trace | ConvertTo-Json -Compress), (New-Object Text.UTF8Encoding $false))
    Move-Item -LiteralPath ($path + '.tmp') -Destination $path
}
$nativeId = $args[-1]
$settings = Get-Content -Raw -LiteralPath $args[-3] | ConvertFrom-Json
$ledger = (Get-Content -Raw -Encoding UTF8 -LiteralPath $env:FIXTURE_MANAGER_RECORD | ConvertFrom-Json).ledger
$pairs = @($ledger.decisions | Where-Object {
    $binds = @($_.changes | Where-Object { $_.BindLocalDirectory.run.run_id -eq $env:FIXTURE_RUN })
    $starts = @($_.changes | Where-Object { $_.BeginNativeLaunch.run.run_id -eq $env:FIXTURE_RUN })
    $binds.Count -eq 1 -and $starts.Count -eq 1
})
$canonical = if ($pairs.Count -eq 1) { ($pairs[0].changes | Where-Object { $_.BindLocalDirectory }).BindLocalDirectory.identity.canonical_at_claim } else { '' }
$proof = @{ version=1; journal_version=$ledger.version; matching_start_decisions=$pairs.Count; canonical_at_claim=$canonical }
[IO.File]::WriteAllText(($env:FIXTURE_START_PROOF + '.tmp'), ($proof | ConvertTo-Json -Compress), (New-Object Text.UTF8Encoding $false))
Move-Item -LiteralPath ($env:FIXTURE_START_PROOF + '.tmp') -Destination $env:FIXTURE_START_PROOF
function Publish-Hook($name, $fields) {
    $hook = $settings.hooks.$name[0].hooks[0]
    $data = @{ session_id=$nativeId; cwd=(Get-Location).ProviderPath; hook_event_name=$name }
    foreach ($key in $fields.Keys) { $data[$key] = $fields[$key] }
    $body = [Text.Encoding]::UTF8.GetBytes(($data | ConvertTo-Json -Depth 6 -Compress))
    Invoke-WebRequest -UseBasicParsing -Uri $hook.url -Method Post -ContentType 'application/json' -Headers @{Authorization=$hook.headers.Authorization} -Body $body -TimeoutSec 3 | Out-Null
}
$manifest = @{ pid=$PID; sessionId=$nativeId; cwd=(Get-Location).ProviderPath; updatedAt=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() }
[IO.File]::WriteAllText((Join-Path $env:FIXTURE_CONFIG "sessions/$PID.json"), ($manifest | ConvertTo-Json -Compress), (New-Object Text.UTF8Encoding $false))
[Console]::WriteLine('fixture-editor-ready')
$line = [Console]::ReadLine()
Fixture-Stage 'readline-returned'
Fixture-Stage 'submit-hook-start'
Publish-Hook 'UserPromptSubmit' @{prompt=$line}
Fixture-Stage 'submit-hook-end'
$identity = Get-Content -Raw -LiteralPath (Join-Path $env:FIXTURE_INBOX 'identity.json') | ConvertFrom-Json
Fixture-Stage 'identity-read-end'
$messageDirectory = Join-Path $env:FIXTURE_INBOX 'messages'
[IO.Directory]::CreateDirectory($messageDirectory) | Out-Null
$message = @{ version=1; manager_id=$identity.manager_id; task_id=$identity.task_id; run=$identity.run; task_revision=$identity.run.task_revision; event_id='fixture-message-1'; sequence=1; payload=@{kind='question'; id='fixture-question'; body='fixture question before receipts'} }
$messageTemporary = Join-Path $messageDirectory 'publishing.tmp'
Fixture-Stage 'question-write-start'
[IO.File]::WriteAllText($messageTemporary, ($message | ConvertTo-Json -Depth 10 -Compress), (New-Object Text.UTF8Encoding $false))
Move-Item -LiteralPath $messageTemporary -Destination (Join-Path $messageDirectory '00000001.json')
Fixture-Stage 'question-published'
foreach ($sequence in 1,2) {
    $payload = if ($sequence -eq 1) { @{ kind='started' } } else { @{ kind='result'; report=$line } }
    $receipt = @{ version=1; manager_id=$identity.manager_id; task_id=$identity.task_id; run=$identity.run; event_id="fixture-$sequence"; sequence=$sequence; payload=$payload }
    $json = $receipt | ConvertTo-Json -Depth 10 -Compress
    $temp = Join-Path $env:FIXTURE_INBOX 'publish.tmp'
    [IO.File]::WriteAllText($temp, $json, (New-Object Text.UTF8Encoding $false))
    Move-Item -LiteralPath $temp -Destination (Join-Path $env:FIXTURE_INBOX ('{0:D8}.json' -f $sequence))
}
Publish-Hook 'Stop' @{stop_hook_active=$false; background_tasks=@(@{id='fixture-bg'; type='shell'; status='running'}); session_crons=@(@{id='fixture-wake'; schedule='* * * * *'; recurring=$true})}
[Console]::WriteLine('fixture-receipts-published')
[Console]::ReadLine() | Out-Null
"#,
    )?;
    let root = f.dir.path().join("receipts");
    let shell = std::env::var_os("SystemRoot").ok_or("SystemRoot missing")?;
    let env = owned_fixture_environment(f, &config, &root, trace)?;
    let command = SpawnConfig {
        program: PathBuf::from(shell)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe")
            .to_string_lossy()
            .into(),
        args: vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("& {{ {} }}", fs::read_to_string(&script)?),
        ],
        env,
        ..SpawnConfig::default()
    };
    LocalClaudeSession::open_with_command(
        &f.store,
        &f.target,
        &f.catalog,
        &root,
        PtySize::new(120, 30),
        command,
        &config,
    )
    .map_err(Into::into)
}

#[cfg(windows)]
fn owned_fixture_environment(
    f: &Fixture,
    config: &Path,
    inbox_root: &Path,
    trace: bool,
) -> Result<std::collections::HashMap<String, String>, Box<dyn std::error::Error>> {
    let trace_root = if trace {
        f.dir
            .path()
            .to_str()
            .ok_or("fixture trace root not UTF-8")?
    } else {
        ""
    };
    Ok(std::collections::HashMap::from([
        // Do not inherit an unrelated trace destination into another fixture.
        ("FIXTURE_TRACE_ROOT".into(), trace_root.into()),
        ("FIXTURE_CONFIG".into(), config.to_string_lossy().into()),
        (
            "FIXTURE_INBOX".into(),
            run_inbox_path(inbox_root, &f.target)
                .to_string_lossy()
                .into(),
        ),
        (
            "FIXTURE_MANAGER_RECORD".into(),
            f.store
                .root()
                .join(format!("{}.json", f.target.manager_id.as_str()))
                .to_string_lossy()
                .into(),
        ),
        ("FIXTURE_RUN".into(), f.target.run.run_id.0.clone()),
        (
            "FIXTURE_START_PROOF".into(),
            f.dir
                .path()
                .join("directory-start-proof.json")
                .to_string_lossy()
                .into(),
        ),
    ]))
}

#[cfg(windows)]
#[test]
fn manager_native_owned_pty_binds_actual_cwd_dispatches_and_collects_receipts() -> TestResult {
    use std::time::{Duration, Instant};
    let f = Fixture::new()?;
    let session = open_owned_fixture_traced(&f, true)?;
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let view = session.inspect()?;
        if view.binding_verified
            && view
                .screen
                .lines()
                .any(|line| line == "fixture-editor-ready")
        {
            break;
        }
        if !view.alive || Instant::now() >= until {
            return Err(format!(
                "fixture never bound: {:?}; {}",
                view.binding_error, view.screen
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(f.run()?.native_launch_attempted);
    let stamp = session.automatic_stamp()?;
    session.paste(
        &f.store,
        &stamp,
        "owned fixture exposes its exact ReadLine editor",
        |text, _| Ok(text.as_bytes().to_vec()),
    )?;
    let until = Instant::now() + Duration::from_secs(5);
    while !session
        .inspect()?
        .screen
        .lines()
        .any(|line| line == "fixture-task")
    {
        if Instant::now() >= until {
            return Err("fixture did not echo complete input; no submit".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !session.inbox().directory().join("00000001.json").exists(),
        "paste must not submit"
    );
    session.confirm_consumed(&f.store, &stamp, "exact full fixture input echoed")?;
    session.submit(&f.store, &stamp, |_| Ok(vec![b'\r']))?;
    let until = Instant::now() + Duration::from_secs(8);
    collect_fixture_question_and_break_file(&session, &f, until)?;
    loop {
        session.collect_observations(&f.store)?;
        session.inbox().collect(&f.store)?;
        if f.run()?.report.is_some()
            && f.run()?
                .claude_turn
                .as_ref()
                .is_some_and(|turn| turn.stop_hook_active.is_some())
        {
            break;
        }
        if Instant::now() >= until {
            return Err("fixture receipts missing; no resubmit".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(f.run()?.report.as_deref(), Some("fixture-task"));
    let turn = f.run()?.claude_turn.ok_or("fixture native hooks missing")?;
    assert_eq!(turn.prompt, "fixture-task");
    assert_eq!(turn.stop_hook_active, Some(false));
    let view = session.inspect()?;
    assert_eq!(view.editor, NativeEditorState::Unverified);
    assert_fixture_activity_snapshot(&view);
    assert!(f.run()?.stopped_evidence.is_none());
    assert!(
        session
            .submit(&f.store, &stamp, |_| Ok(vec![b'\r']))
            .is_err()
    );
    reject_changed_manifest(&session, &f)?;
    collect_fixture_notifications_without_report_files(&session, &f)?;
    let child = Arc::clone(&session.guard.pty);
    drop(session);
    let until = Instant::now() + Duration::from_secs(8);
    while !child.lock().map_err(|_| "child poisoned")?.try_wait()? {
        if Instant::now() >= until {
            return Err("owned fixture child exit not observed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[cfg(windows)]
fn collect_fixture_question_and_break_file(
    session: &LocalClaudeSession,
    f: &Fixture,
    until: std::time::Instant,
) -> TestResult {
    use muxdock_core::manager_messages::MessageId;
    use std::time::{Duration, Instant};
    let observation_started = Instant::now();
    loop {
        session.collect_observations(&f.store)?;
        let progress = session.collect_messages(&f.store)?;
        if progress.accepted == 1 {
            break;
        }
        if Instant::now() >= until {
            return Err(format!(
                "fixture question missing; no resubmit; elapsed={:?}; progress={progress:?}; {}",
                observation_started.elapsed(),
                fixture_question_diagnostic(session, f)
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let saved = f.store.load(&f.target.manager_id)?;
    let message = &saved.ledger().messages().messages()[&MessageId("fixture-question".into())];
    assert_eq!(message.draft.body, "fixture question before receipts");
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 1);
    assert_eq!(session.collect_messages(&f.store)?.accepted, 0);
    assert_eq!(f.store.load(&f.target.manager_id)?, saved);
    assert!(f.run()?.report.is_none() && f.run()?.stopped_evidence.is_none());
    let stamp = session.automatic_stamp()?;
    let held = session
        .messages
        .try_lock()
        .map_err(|_| "fixture collector busy")?;
    let error = session
        .collect_messages(&f.store)
        .err()
        .ok_or("concurrent collection did not report Busy")?;
    assert!(matches!(error.cause, ManagerStoreError::Busy));
    assert_eq!(error.progress.next_sequence, None);
    assert_eq!(session.automatic_stamp()?, stamp);
    drop(held);
    fs::write(
        session.inbox().directory().join("messages/00000001.json"),
        b"{",
    )?;
    assert!(session.collect_messages(&f.store).is_err());
    assert!(f.run()?.report.is_none());
    Ok(())
}

#[cfg(windows)]
fn fixture_question_diagnostic(session: &LocalClaudeSession, f: &Fixture) -> String {
    let observation = session.inspect().map(|view| {
        (
            view.alive,
            view.binding_verified,
            view.output_bytes,
            view.reader_error,
            view.hook_error.is_some(),
            view.screen,
        )
    });
    let phases = [
        "readline-returned",
        "submit-hook-start",
        "submit-hook-end",
        "identity-read-end",
        "question-write-start",
        "question-published",
    ];
    let stages: Vec<_> = phases
        .into_iter()
        .map(|phase| {
            let read =
                read_receipt(&f.dir.path().join(format!("trace-{phase}.json"))).map(|bytes| {
                    bytes.map(|bytes| {
                        if bytes.len() > 1024 {
                            return "oversized trace".to_owned();
                        }
                        serde_json::from_slice::<serde_json::Value>(&bytes)
                            .map_or_else(|_| "invalid trace JSON".into(), |value| value.to_string())
                    })
                });
            (phase, read)
        })
        .collect();
    let files: Vec<_> = [
        "identity.json",
        "messages",
        "messages/publishing.tmp",
        "messages/00000001.json",
        "00000001.json",
        "00000002.json",
    ]
    .into_iter()
    .map(|name| {
        (
            name,
            fs::metadata(session.inbox().directory().join(name))
                .map(|meta| (meta.is_file(), meta.len()))
                .map_err(|error| error.kind()),
        )
    })
    .collect();
    let saved = f.run().map(|run| {
        (
            run.native_input.map(|input| input.phase),
            run.claude_turn.is_some(),
            run.started,
            run.report.is_some(),
        )
    });
    format!(
        "observation(alive,binding,output_bytes,reader_error,hook_error_present,screen)={observation:?}; stages={stages:?}; files={files:?}; saved(input,prompt_observed,started,report)={saved:?}"
    )
}

#[cfg(windows)]
fn collect_fixture_notifications_without_report_files(
    session: &LocalClaudeSession,
    f: &Fixture,
) -> TestResult {
    use muxdock_core::manager_messages::MessageKind;
    let original = f.run()?;
    let stamp = session.automatic_stamp()?;
    let fixture_root = fs::canonicalize(f.dir.path())?;
    let inbox = fs::canonicalize(session.inbox().directory())?;
    assert!(inbox != fixture_root && inbox.starts_with(&fixture_root));
    let manifest = fs::canonicalize(&session.guard.manifest)?;
    assert!(manifest.starts_with(&fixture_root));
    fs::remove_file(manifest)?;
    // Registered receipt directories are intentionally held against deletion.
    // Remove only the fixture's known original files; directory-loss recovery is
    // covered separately after the runtime/collectors have released their holds.
    for name in [
        "identity.json",
        "00000001.json",
        "00000002.json",
        "native-hooks.json",
    ] {
        fs::remove_file(inbox.join(name))?;
    }
    fs::remove_file(inbox.join("messages/00000001.json"))?;
    fs::remove_dir(inbox.join("messages"))?;
    // Missing native identity and files cannot discard committed reports. An
    // empty hook queue still returns zero; it does not verify a live binding.
    assert!(!session.inspect()?.binding_verified);
    assert_eq!(session.collect_observations(&f.store)?, 0);
    assert!(session.inbox().collect(&f.store).is_err());
    assert!(session.collect_messages(&f.store).is_err());
    let created = session.collect_receipt_notifications(&f.store)?;
    assert_eq!(created.created, 2);
    assert_eq!(created.missing_receipts, 0);
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 3);
    assert_eq!(
        saved
            .ledger()
            .messages()
            .messages()
            .values()
            .filter(|message| matches!(
                &message.draft.kind,
                MessageKind::RunReceiptNotification { .. }
            ))
            .count(),
        2
    );
    let repeated = session.collect_receipt_notifications(&f.store)?;
    assert_eq!(repeated.created, 0);
    assert_eq!(repeated.existing, 2);
    assert_eq!(f.store.load(&f.target.manager_id)?, saved);
    assert_eq!(f.run()?, original);
    assert_eq!(session.automatic_stamp()?, stamp);
    assert!(inbox.is_dir());
    assert!(!inbox.join("identity.json").exists());
    Ok(())
}

#[cfg(windows)]
fn assert_fixture_activity_snapshot(view: &NativeSessionView) {
    assert_eq!(
        view.activity_stop.attribution,
        crate::manager_activity::StopAttribution::MatchesLiveBinding
    );
    assert!(matches!(view.activity_stop.background_tasks,
        crate::manager_activity::RegistryObservation::Reported(ref tasks)
        if tasks.len() == 1 && tasks[0].id == "fixture-bg"));
    assert!(matches!(view.activity_stop.scheduled_wakes,
        crate::manager_activity::RegistryObservation::Reported(ref wakes)
        if wakes.len() == 1 && wakes[0].id == "fixture-wake"));
    assert_eq!(
        view.activity_stop.all_activity,
        crate::manager_activity::AllActivityState::Unverified
    );
}

/// Separately requested native acceptance. Never part of the unattended gate:
/// uses the installed Claude TUI, no model prompt, and only its owned child.
#[test]
#[ignore = "opt-in real Claude launch/binding acceptance; no model task or GUI"]
fn manager_native_real_claude_launch_binding() -> TestResult {
    use std::time::{Duration, Instant};
    let f = Fixture::new()?;
    let mut session = LocalClaudeSession::open(
        &f.store,
        &f.target,
        &f.catalog,
        &f.dir.path().join("receipts"),
        PtySize::new(120, 30),
    )?;
    let validation = wait_for_real_binding(&f, &mut session);
    let child = Arc::clone(&session.guard.pty);
    drop(session);
    let until = Instant::now() + Duration::from_secs(8);
    while !child.lock().map_err(|_| "child poisoned")?.try_wait()? {
        if Instant::now() >= until {
            return Err("owned real Claude exit not observed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!(
        "Owned Claude child handle confirms exit. No existing session was opened or terminated."
    );
    validation
}

#[test]
fn manager_native_committed_receipt_survives_source_removal_and_ids_are_unambiguous() -> TestResult
{
    let f = Fixture::new()?;
    let inbox = f.inbox()?;
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    assert_eq!(inbox.collect(&f.store)?, 1);
    fs::remove_file(inbox.directory().join("00000001.json"))?;
    let mut result = f.receipt(2);
    result.event_id = f.receipt(1).event_id;
    publish(&inbox, &result)?;
    assert!(inbox.collect(&f.store).is_err());
    fs::write(
        inbox.directory().join("00000002.json"),
        serde_json::to_vec(&f.receipt(2))?,
    )?;
    assert_eq!(inbox.collect(&f.store)?, 1);
    assert!(f.run()?.report.is_some());
    let mut first = f.target.clone();
    first.run.run_id.0 = "a\0b".into();
    first.run.launch_id = "c".into();
    let mut second = f.target.clone();
    second.run.run_id.0 = "a".into();
    second.run.launch_id = "b\0c".into();
    assert_ne!(
        run_inbox_path(f.dir.path(), &first),
        run_inbox_path(f.dir.path(), &second)
    );
    Ok(())
}

fn wait_for_real_binding(f: &Fixture, session: &mut LocalClaudeSession) -> TestResult {
    use std::time::{Duration, Instant};
    let until = Instant::now() + Duration::from_secs(30);
    let mut down_attempts = 0;
    let mut next_navigation = Instant::now();
    let mut trust_confirmed = false;
    loop {
        let view = session.inspect()?;
        if view.binding_verified {
            assert_eq!(view.editor, NativeEditorState::Unverified);
            assert!(f.run()?.native_input.is_none());
            println!(
                "Real Claude owned process/session-id/actual-cwd binding verified; editor remains unverified; no task input sent."
            );
            return Ok(());
        }
        // Scenario-specific human operator for this NEW EMPTY fixture only.
        // Exact path/menu/selection checks; bounded navigation, observed Yes, one Enter.
        // Navigation pacing is not readiness evidence; only the changed selection permits Enter.
        // This is not installed as a production readiness/menu recognizer.
        let lines = view.screen.lines().map(str::trim).collect::<Vec<_>>();
        let own_folder = lines.contains(&f.catalog.projects[0].path.as_str());
        let complete_menu = own_folder
            && lines.contains(&"Accessing workspace:")
            && lines.contains(&"Enter to confirm · Esc to cancel");
        if down_attempts < 3
            && Instant::now() >= next_navigation
            && complete_menu
            && lines.contains(&"❯ No, exit")
            && lines.contains(&"Yes, I trust this folder")
        {
            let down: &[u8] = if view.modes.cursor_keys_application {
                b"\x1bOB"
            } else {
                b"\x1b[B"
            };
            session.write_human(down)?;
            down_attempts += 1;
            next_navigation = Instant::now() + Duration::from_secs(1);
        } else if down_attempts > 0
            && Instant::now() >= next_navigation
            && !trust_confirmed
            && complete_menu
            && lines.contains(&"❯ Yes, I trust this folder")
        {
            session.write_human(b"\r")?;
            trust_confirmed = true;
        }
        if !view.alive || Instant::now() >= until {
            let screen = view
                .screen
                .lines()
                .filter(|line| !line.contains("http") && !line.contains("claude.ai"))
                .take(24)
                .collect::<Vec<_>>()
                .join("\n");
            return Err(format!("real Claude binding was not verified: {:?}; no task input sent; navigation attempts={down_attempts}, confirmation sent={trust_confirmed}, win32={}; startup screen: {screen}", view.binding_error, view.modes.win32_input_mode).into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "opt-in real Claude HTTP hook wiring; one human-routed no-tools prompt"]
fn manager_native_real_claude_hook_observation() -> TestResult {
    use crate::manager_claude_hooks::HookEvent;
    use std::time::{Duration, Instant};
    let input = "Reply only MD_HOOK_42. Do not use tools.";
    let f = Fixture::with_input(input)?;
    let mut session = LocalClaudeSession::open(
        &f.store,
        &f.target,
        &f.catalog,
        &f.dir.path().join("receipts"),
        PtySize::new(120, 30),
    )?;
    let validation = (|| -> TestResult {
        wait_for_real_binding(&f, &mut session)?;
        // Scenario-specific manual operator for a short ASCII prompt. This does
        // not call the trusted automatic evidence ports or certify readiness.
        session.write_human(input.as_bytes())?;
        let until = Instant::now() + Duration::from_secs(8);
        // Claude 2.1.263 renders an NBSP between prompt chrome and content.
        // Match that exact separator; do not normalize or search the payload.
        let expected = format!("❯\u{a0}{input}");
        loop {
            let view = session.inspect()?;
            if view.screen.lines().any(|line| line.trim() == expected) {
                break;
            }
            if !view.alive || Instant::now() >= until {
                return Err(format!(
                    "manual prompt was not fully visible; no Enter sent; screen: {}",
                    view.screen
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        session.write_human(b"\r")?;
        let until = Instant::now() + Duration::from_secs(45);
        loop {
            let callbacks = session.hooks.test_payloads()?;
            let prompt_seen = callbacks.iter().any(|p| {
                matches!(&p.event,
                HookEvent::UserPromptSubmit { prompt } if prompt == input)
            });
            let stop_seen = callbacks
                .iter()
                .any(|p| matches!(p.event, HookEvent::Stop { .. }));
            if prompt_seen && stop_seen {
                session.guard.verify()?;
                for callback in &callbacks {
                    assert_eq!(callback.session_id, session.guard.session_id);
                    assert_eq!(fs::canonicalize(&callback.cwd)?, session.guard.directory);
                    assert!(callback.agent_id.is_none());
                }
                // Human callbacks cannot be adopted into automatic Run input.
                assert!(session.collect_observations(&f.store).is_err());
                assert!(f.run()?.native_input.is_none());
                assert!(f.run()?.claude_turn.is_none());
                assert!(f.run()?.stopped_evidence.is_none());
                assert_eq!(session.inspect()?.editor, NativeEditorState::Unverified);
                println!(
                    "Real Claude exact UserPromptSubmit and Stop HTTP callbacks verified for owned UUID/cwd; human input; no automatic readiness, consumption or stop authorization."
                );
                return Ok(());
            }
            if !session.inspect()?.alive || Instant::now() >= until {
                return Err(format!("native hooks incomplete: prompt={prompt_seen}, stop={stop_seen}, transport={:?}; no resubmit", session.hooks.error()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })();
    let child = Arc::clone(&session.guard.pty);
    drop(session);
    let until = Instant::now() + Duration::from_secs(8);
    while !child
        .lock()
        .map_err(|_| "owned child poisoned")?
        .try_wait()?
    {
        if Instant::now() >= until {
            return Err("owned hook-validation child exit not observed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("Owned hook-validation child handle confirms exit.");
    validation
}

#[cfg(windows)]
fn reject_changed_manifest(session: &LocalClaudeSession, f: &Fixture) -> TestResult {
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&read_receipt(&session.guard.manifest)?.ok_or("manifest missing")?)?;
    for (key, value) in [
        ("pid", serde_json::json!(session.guard.pid + 1)),
        ("sessionId", serde_json::json!("other")),
        ("cwd", serde_json::json!(f.dir.path().to_string_lossy())),
        ("updatedAt", serde_json::json!(0)),
    ] {
        let old = manifest[key].clone();
        manifest[key] = value;
        fs::write(&session.guard.manifest, serde_json::to_vec(&manifest)?)?;
        assert!(
            !session.inspect()?.binding_verified,
            "accepted mismatched {key}"
        );
        manifest[key] = old;
    }
    fs::write(&session.guard.manifest, serde_json::to_vec(&manifest)?)?;
    Ok(())
}
