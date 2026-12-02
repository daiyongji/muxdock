use super::*;

#[path = "manager_dependency_read_tests.rs"]
mod dependency_tests;
#[path = "manager_project_read_tests.rs"]
mod project_tests;
#[path = "manager_session_read_tests.rs"]
mod session_tests;
use crate::manager_store::acquire_lock;
use muxdock_core::manager::{
    Change, DecisionRequest, ExecutionHost, OperationId, RunRef, RunRequest, TaskSpec,
};
use muxdock_core::manager_dispatch::{ControlStamp, NativeInputEvent};
use muxdock_core::manager_messages::{MessageDraft, MessageEvent};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::parse_catalog;
use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "reader fixture".into(),
            workspace: dir.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='alpha'\nname='alpha'\npath='/missing-old-project'\ntarget='local'\n[[project]]\nid='beta'\nname='beta'\npath='/missing-other-project'\ntarget='local'\n",
        )?;
        store.revise(
            manager.id(),
            0,
            &[
                WorkspaceChange::LinkProject {
                    project_id: "alpha".into(),
                    agent: None,
                },
                WorkspaceChange::LinkProject {
                    project_id: "beta".into(),
                    agent: None,
                },
            ],
            &catalog,
        )?;
        let f = Self {
            dir,
            store,
            id: manager.id().clone(),
        };
        f.commit(vec![
            goal("g1", "original goal"),
            goal("g2", "other goal"),
            task("t1", "g1", "alpha"),
            task("t2", "g2", "beta"),
            run("r-old", 1, "/missing-original"),
        ])?;
        Ok(f)
    }
    fn populated() -> Result<Self, Box<dyn std::error::Error>> {
        let f = Self::new()?;
        let control = ControlStamp {
            controller_id: "CONTROL_SECRET".into(),
            generation: 1,
        };
        let input = |event| Change::NativeInput {
            run: reference("r-old", 1),
            event,
        };
        f.commit(vec![
            input(NativeInputEvent::Begin {
                control: control.clone(),
                readiness_evidence: "READINESS_SECRET".into(),
            }),
            input(NativeInputEvent::Written {
                control: control.clone(),
            }),
            input(NativeInputEvent::Consumed {
                control: control.clone(),
                evidence: "CONSUMPTION_SECRET".into(),
            }),
            input(NativeInputEvent::BeginSubmit {
                control: control.clone(),
            }),
            input(NativeInputEvent::Submitted { control }),
            Change::Started {
                run: reference("r-old", 1),
            },
            Change::Report {
                run: reference("r-old", 1),
                report: "  full original report\n".into(),
            },
            Change::ConfirmStopped {
                run: reference("r-old", 1),
                evidence: "STOP_SECRET".into(),
            },
            Change::ReviseTask {
                id: TaskId("t1".into()),
                spec: spec("revised task"),
            },
            run("r-new", 2, "/missing-new-location"),
            message("m1", 1, MessageDirection::Inbox, &"é".repeat(200)),
            message("m2", 2, MessageDirection::Inbox, "new pending question"),
            message("m3", 1, MessageDirection::Outbox, "received response"),
            message("m4", 2, MessageDirection::Outbox, "unsent intent"),
        ])?;
        let saved = f.store.load(&f.id)?;
        let get_ref =
            |id: &str| saved.ledger().messages().messages()[&MessageId(id.into())].reference();
        f.commit(vec![
            Change::Message(MessageEvent::ResolveInbox {
                messages: vec![get_ref("m1")],
            }),
            Change::Message(MessageEvent::AcknowledgeReceipt(get_ref("m3"))),
        ])?;
        Ok(f)
    }
    fn commit(&self, changes: Vec<Change>) -> Result<(), Box<dyn std::error::Error>> {
        let saved = self.store.load(&self.id)?;
        let source = format!("fixture-{}", saved.ledger().revision());
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.clone()),
                operation_id: OperationId(source),
                expected_revision: saved.ledger().revision(),
                rationale: "CALLBACK_CREDENTIAL_SECRET is journal-only".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn reader(&self) -> ManagerReader {
        ManagerReader::new(
            FileManagerWorkspaces::at(self.store.root()),
            self.id.clone(),
        )
    }
    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }
    fn read(&self, query: Value) -> Result<ReadView, Box<dyn std::error::Error>> {
        Ok(self.reader().read(serde_json::from_value(query)?)?)
    }
}
fn spec(objective: &str) -> muxdock_core::manager::TaskSpec {
    TaskSpec {
        objective: objective.into(),
        scope: "fixture scope".into(),
        acceptance: "fixture checks".into(),
    }
}
fn goal(id: &str, objective: &str) -> Change {
    Change::CreateGoal {
        id: GoalId(id.into()),
        objective: objective.into(),
        acceptance: "goal checks".into(),
    }
}
fn task(id: &str, goal: &str, project: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: Some(GoalId(goal.into())),
        project_id: project.into(),
        spec: spec("original task"),
    }
}
fn reference(id: &str, revision: u64) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: revision,
        launch_id: format!("launch-{id}"),
    }
}
fn run(id: &str, revision: u64, directory: &str) -> Change {
    Change::PrepareRun(RunRequest {
        id: RunId(id.into()),
        task_id: TaskId("t1".into()),
        task_revision: revision,
        location: LocationSnapshot {
            location_id: format!("location-{id}"),
            version: revision,
            host: ExecutionHost::Local,
            directory: directory.into(),
        },
        session: SessionSnapshot {
            agent: Agent::ClaudeCode,
            launch_id: format!("launch-{id}"),
            native_session_id: Some(format!("native-{id}")),
        },
        input: "  original persisted input\r\n\t".into(),
    })
}
fn message(id: &str, revision: u64, direction: MessageDirection, body: &str) -> Change {
    let run = if revision == 1 { "r-old" } else { "r-new" };
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId("t1".into()),
            task_revision: revision,
            run: Some(reference(run, revision)),
        },
        direction,
        kind: MessageKind::Question,
        body: body.into(),
    }))
}

#[test]
fn manager_read_views_keep_original_run_and_spec_revision_with_explicit_snapshot_metadata()
-> TestResult {
    let f = Fixture::populated()?;
    let view = f.read(serde_json::json!({"view":"overview"}))?;
    assert_eq!(view.view_version, READ_VIEW_VERSION);
    assert!(view.snapshot_only);
    assert_eq!(view.data["goals"], 2);
    assert_eq!(view.data["tasks"], 2);
    assert_eq!(view.data["runs"], 2);
    assert_eq!(view.data["pending_inbox"], 1);
    assert_eq!(view.data["unreceived_outbox"], 1);
    assert_eq!(view.data["received_outbox_pending_processing"], 1);
    let old = f.read(serde_json::json!({"view":"task","task_id":"t1","spec_revision":1}))?;
    assert_eq!(old.data["selected_revision"], 1);
    assert_eq!(old.data["current_revision"], 2);
    assert_eq!(old.data["objective"], "original task");
    let current = f.read(serde_json::json!({"view":"task","task_id":"t1"}))?;
    assert_eq!(current.data["objective"], "revised task");
    let old = f.read(serde_json::json!({"view":"run","run_id":"r-old"}))?;
    assert_eq!(old.data["location"]["directory"], "/missing-original");
    assert_eq!(old.data["session"]["native_session_id"], "native-r-old");
    assert_eq!(old.data["task_revision"], 1);
    assert_eq!(old.data["input"], "  original persisted input\r\n\t");
    assert_eq!(old.data["report"], "  full original report\n");
    assert_eq!(old.data["stored"]["input_phase"], "Submitted");
    assert_eq!(old.data["stored"]["stopped_evidence_recorded"], true);
    Ok(())
}

#[test]
fn manager_read_filters_entity_ownership_and_pending_status_without_processing() -> TestResult {
    let f = Fixture::populated()?;
    let before = f.store.load(&f.id)?;
    let tasks = f.read(serde_json::json!({"view":"tasks","goal_id":"g1","project_id":"alpha"}))?;
    assert_eq!(tasks.data.as_array().ok_or("not array")?.len(), 1);
    assert_eq!(tasks.data[0]["id"], "t1");
    assert!(
        f.read(serde_json::json!({"view":"runs","task_id":"t2"}))?
            .data
            .as_array()
            .ok_or("not array")?
            .is_empty()
    );
    for (filter, id) in [
        ("pending_inbox", "m2"),
        ("unreceived_outbox", "m4"),
        ("received_outbox_pending_processing", "m3"),
    ] {
        let messages = f.read(serde_json::json!({"view":"messages","filter":filter}))?;
        assert_eq!(messages.data.as_array().ok_or("not array")?.len(), 1);
        assert_eq!(messages.data[0]["id"], id);
    }
    let messages = f.read(serde_json::json!({"view":"messages","run_id":"r-old"}))?;
    assert_eq!(messages.data.as_array().ok_or("not array")?.len(), 2);
    let query: ReadQuery = serde_json::from_value(
        serde_json::json!({"view":"messages","task_id":"t2","run_id":"r-old"}),
    )?;
    assert_eq!(f.reader().read(query), Err(ReadError::InvalidQuery));
    assert_eq!(f.store.load(&f.id)?, before);
    let message = f.read(serde_json::json!({"view":"message","message_id":"m1"}))?;
    assert_eq!(message.data["processing"]["state"], "resolved");
    assert_eq!(message.data["body"], "é".repeat(200));
    Ok(())
}

#[test]
fn manager_read_pagination_requires_revision_and_scoped_cursor_then_rejects_mixed_snapshots()
-> TestResult {
    let f = Fixture::populated()?;
    let first = f.read(serde_json::json!({"view":"goals","page":{"limit":1}}))?;
    assert_eq!(first.data[0]["id"], "g1");
    assert_eq!(
        first.next_cursor,
        Some(ReadCursor::Id {
            after_id: "g1".into()
        })
    );
    let next = serde_json::json!({"view":"goals","page":{"limit":1,"after_id":"g1","expected_ledger_revision":first.ledger_revision}});
    assert_eq!(f.read(next.clone())?.data[0]["id"], "g2");
    let missing_revision: ReadQuery =
        serde_json::from_value(serde_json::json!({"view":"goals","page":{"after_id":"g1"}}))?;
    assert_eq!(
        f.reader().read(missing_revision),
        Err(ReadError::InvalidQuery)
    );
    let bad_cursor: ReadQuery = serde_json::from_value(
        serde_json::json!({"view":"runs","task_id":"t2","page":{"after_id":"r-old","expected_ledger_revision":first.ledger_revision}}),
    )?;
    assert_eq!(f.reader().read(bad_cursor), Err(ReadError::InvalidQuery));
    let messages = f.read(serde_json::json!({"view":"messages","page":{"limit":2}}))?;
    assert_eq!(
        messages.next_cursor,
        Some(ReadCursor::Message { after_sequence: 2 })
    );
    let next_messages = f.read(serde_json::json!({"view":"messages","page":{"after_sequence":2,"expected_ledger_revision":messages.ledger_revision}}))?;
    assert_eq!(next_messages.data[0]["id"], "m3");
    f.commit(vec![goal("g3", "new goal")])?;
    assert!(matches!(
        f.reader().read(serde_json::from_value(next)?),
        Err(ReadError::StaleRevision { .. })
    ));
    Ok(())
}

#[test]
fn manager_read_queries_reject_unknown_scope_permission_fields_and_invalid_limits() -> TestResult {
    for query in [
        serde_json::json!({"view":"overview","manager_id":"manager-other"}),
        serde_json::json!({"view":"overview","root":"C:/private"}),
        serde_json::json!({"view":"run","run_id":"r-old","evidence":"ready"}),
        serde_json::json!({"view":"goals","page":{"limit":2,"root":"C:/private"}}),
        serde_json::json!({"view":"messages","filter":"confirmed_stopped"}),
        serde_json::json!({"view":"tasks","goal_id":"g1","unknown":true}),
        serde_json::json!({"view":"dispatch"}),
    ] {
        assert!(serde_json::from_value::<ReadQuery>(query).is_err());
    }
    let f = Fixture::new()?;
    for limit in [0, MAX_PAGE_LIMIT + 1] {
        let query = ReadQuery::Goals {
            page: IdPage {
                limit,
                ..IdPage::default()
            },
        };
        assert_eq!(f.reader().read(query), Err(ReadError::InvalidQuery));
    }
    assert_eq!(
        f.reader().read(ReadQuery::Task {
            task_id: TaskId("t1".into()),
            spec_revision: Some(0)
        }),
        Err(ReadError::InvalidQuery)
    );
    assert_eq!(
        f.reader().read(ReadQuery::Task {
            task_id: TaskId("t1".into()),
            spec_revision: Some(999)
        }),
        Err(ReadError::NotFound)
    );
    assert_eq!(
        f.reader().read(ReadQuery::Goal {
            goal_id: GoalId("missing".into())
        }),
        Err(ReadError::NotFound)
    );
    Ok(())
}

#[test]
fn manager_read_preview_preserves_utf8_and_full_item_overflow_counts_json_escaping() -> TestResult {
    let f = Fixture::new()?;
    let text = format!("{}🦀tail", "é".repeat(127));
    f.commit(vec![
        goal("g-utf8", &text),
        goal("g-huge", &"\"".repeat(MAX_VIEW_BYTES / 2)),
    ])?;
    let list = f.read(serde_json::json!({"view":"goals"}))?;
    let values = list.data.as_array().ok_or("not array")?;
    let unicode = values
        .iter()
        .find(|value| value["id"] == "g-utf8")
        .ok_or("missing goal")?;
    assert_eq!(unicode["objective"]["text"], "é".repeat(127));
    assert_eq!(unicode["objective"]["truncated"], true);
    assert_eq!(unicode["objective"]["total_bytes"], text.len());
    assert!(
        unicode["objective"]["text"]
            .as_str()
            .ok_or("not string")?
            .len()
            <= MAX_PREVIEW_BYTES
    );
    assert_eq!(
        f.read(serde_json::json!({"view":"goal","goal_id":"g-utf8"}))?
            .data["objective"],
        text
    );
    assert_eq!(
        f.reader().read(ReadQuery::Goal {
            goal_id: GoalId("g-huge".into())
        }),
        Err(ReadError::TooLarge)
    );
    assert!(serde_json::to_vec(&list)?.len() <= MAX_VIEW_BYTES);
    Ok(())
}

#[test]
fn manager_read_excludes_raw_native_evidence_controller_and_journal_credentials() -> TestResult {
    let f = Fixture::populated()?;
    let mut output = String::new();
    for query in [
        serde_json::json!({"view":"overview"}),
        serde_json::json!({"view":"runs","task_id":"t1"}),
        serde_json::json!({"view":"run","run_id":"r-old"}),
        serde_json::json!({"view":"task","task_id":"t1"}),
        serde_json::json!({"view":"messages"}),
    ] {
        output.push_str(&serde_json::to_string(&f.read(query)?)?);
    }
    for secret in [
        "READINESS_SECRET",
        "CONSUMPTION_SECRET",
        "STOP_SECRET",
        "CONTROL_SECRET",
        "CALLBACK_CREDENTIAL_SECRET",
    ] {
        assert!(!output.contains(secret), "leaked {secret}");
    }
    assert!(!output.contains("readiness_evidence") && !output.contains("consumption_evidence"));
    assert!(!output.contains("controller_id") && !output.contains("rationale"));
    assert!(!output.contains(&f.store.root().to_string_lossy().to_string()));
    Ok(())
}

#[test]
fn manager_read_does_not_write_or_take_sidecar_lock_and_preserves_file_times() -> TestResult {
    let f = Fixture::populated()?;
    let path = f.path();
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let sentinel = UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    for file in [&path, &lock_path] {
        File::options()
            .write(true)
            .open(file)?
            .set_modified(sentinel)?;
    }
    let before = fs::read(&path)?;
    let lock_before = fs::read(&lock_path)?;
    let held = acquire_lock(&path)?;
    for query in [
        ReadQuery::Overview {},
        ReadQuery::Goals {
            page: IdPage::default(),
        },
        ReadQuery::Message {
            message_id: MessageId("m2".into()),
        },
    ] {
        assert!(f.reader().read(query).is_ok());
    }
    drop(held);
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(fs::read(&lock_path)?, lock_before);
    assert_eq!(fs::metadata(&path)?.modified()?, sentinel);
    assert_eq!(fs::metadata(&lock_path)?.modified()?, sentinel);
    Ok(())
}

#[test]
fn manager_read_legacy_v1_does_not_upgrade_and_missing_store_is_never_created() -> TestResult {
    let f = Fixture::new()?;
    let mut json: Value = serde_json::from_slice(&fs::read(f.path())?)?;
    json["version"] = 1.into();
    json.as_object_mut()
        .ok_or("not object")?
        .remove("native_launch_budget");
    assert_eq!(json["ledger"]["version"], 1);
    fs::write(f.path(), serde_json::to_vec(&json)?)?;
    let before = fs::read(f.path())?;
    assert!(f.reader().read(ReadQuery::Overview {}).is_ok());
    assert_eq!(fs::read(f.path())?, before);
    let missing = f.dir.path().join("missing-registry");
    let reader = ManagerReader::new(FileManagerWorkspaces::at(&missing), f.id);
    assert_eq!(
        reader.read(ReadQuery::Overview {}),
        Err(ReadError::Unavailable)
    );
    assert!(!missing.exists());
    Ok(())
}

#[test]
fn manager_read_errors_do_not_expose_paths_or_corrupt_json_and_scope_cannot_expand() -> TestResult {
    let f = Fixture::new()?;
    let other = f.store.create(ManagerSettings {
        name: "other".into(),
        workspace: f.dir.path().join("other"),
        agent: Agent::Codex,
    })?;
    let other_reader = ManagerReader::new(
        FileManagerWorkspaces::at(f.store.root()),
        other.id().clone(),
    );
    assert_eq!(
        other_reader.read(ReadQuery::Goal {
            goal_id: GoalId("g1".into())
        }),
        Err(ReadError::NotFound)
    );
    assert_eq!(other_reader.read(ReadQuery::Overview {})?.data["goals"], 0);
    fs::write(f.path(), b"{\"SECRET_JSON_FRAGMENT\":\"C:/SECRET_PATH\"")?;
    let error = f
        .reader()
        .read(ReadQuery::Overview {})
        .err()
        .ok_or("corrupt ledger accepted")?;
    assert_eq!(error.code(), "unavailable");
    assert!(!error.to_string().contains("SECRET") && !error.to_string().contains("registry"));
    assert!(std::error::Error::source(&error).is_none());
    Ok(())
}

#[test]
fn manager_read_overview_reports_stored_launch_budget_and_count_without_granting_authority()
-> TestResult {
    let f = Fixture::populated()?;
    let initial = f.read(serde_json::json!({"view":"overview"}))?;
    assert_eq!(initial.data["native_launch_budget"], "unspecified");
    assert_eq!(initial.data["local_native_launch_attempts"], 0);
    let saved = f.store.load(&f.id)?;
    f.store.revise(
        &f.id,
        saved.revision(),
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(7),
        }],
        &parse_catalog("version=2\n")?,
    )?;
    f.commit(vec![Change::BeginNativeLaunch {
        run: reference("r-new", 2),
    }])?;
    let before = f.store.load(&f.id)?;
    let view = f.read(serde_json::json!({"view":"overview"}))?;
    assert_eq!(
        view.data["native_launch_budget"],
        serde_json::json!({"limited":7})
    );
    assert_eq!(view.data["local_native_launch_attempts"], 1);
    assert!(view.snapshot_only);
    assert_eq!(f.store.load(&f.id)?, before);
    Ok(())
}
