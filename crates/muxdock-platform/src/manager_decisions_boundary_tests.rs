use std::fs;
use std::path::PathBuf;
use std::sync::Barrier;

use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, ExecutionHost, LocationSnapshot, OperationId, RunId,
    RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    MessageProcessing, MessageRef,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};
use serde_json::{Value, json};

use super::{ManagerDecisions, ResolveRequest};
use crate::manager_workspace_store::FileManagerWorkspaces;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct BoundaryFixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    question: MessageRef,
}

impl BoundaryFixture {
    fn new(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let saved = store.create(ManagerSettings {
            name: name.into(),
            workspace: dir.path().join("management"),
            agent: Agent::Codex,
        })?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "isolated project".into(),
                target: ProjectTargetSpec::Local,
                path: project.to_str().ok_or("non UTF-8 fixture")?.into(),
            }],
        };
        store.revise(
            saved.id(),
            0,
            &[WorkspaceChange::LinkProject {
                project_id: "project".into(),
                agent: None,
            }],
            &catalog,
        )?;
        let run = RunRef {
            run_id: RunId("original-run".into()),
            task_revision: 1,
            launch_id: format!("original-launch-{name}"),
        };
        store.transact(
            saved.id(),
            1,
            DecisionRequest {
                source_event: EventId("boundary-setup".into()),
                operation_id: OperationId("boundary-setup".into()),
                expected_revision: 0,
                rationale: "stored test data only; no native lifecycle".into(),
                changes: seed_changes(&run, &catalog.projects[0].path),
            },
        )?;
        let question = store.load(saved.id())?.ledger().messages().messages()
            [&MessageId("question".into())]
            .reference();
        Ok(Self {
            dir,
            store,
            id: saved.id().clone(),
            question,
        })
    }

    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }

    fn planner(&self) -> Result<ManagerDecisions, super::DecisionError> {
        ManagerDecisions::new(&self.store, self.id.clone())
    }

    fn request(&self, processing: &str, reply: &str) -> Result<Value, Box<dyn std::error::Error>> {
        let saved = self.store.load(&self.id)?;
        Ok(json!({
            "expected_configuration_revision": saved.revision(),
            "expected_ledger_revision": saved.ledger().revision(),
            "processing_id": processing,
            "messages": [&self.question],
            "answers": [{"question_id":"question","reply_id":reply,"body":"  exact 回答🙂\r\n\tline\n"}]
        }))
    }
}

fn seed_changes(run: &RunRef, directory: &str) -> Vec<Change> {
    vec![
        Change::CreateTask {
            id: TaskId("task".into()),
            goal_id: None,
            project_id: "project".into(),
            spec: TaskSpec {
                objective: "original objective".into(),
                scope: "isolated data".into(),
                acceptance: "automated checks".into(),
            },
        },
        Change::PrepareRun(RunRequest {
            id: run.run_id.clone(),
            task_id: TaskId("task".into()),
            task_revision: 1,
            location: LocationSnapshot {
                location_id: "original-location".into(),
                version: 1,
                host: ExecutionHost::Local,
                directory: directory.into(),
            },
            session: SessionSnapshot {
                agent: Agent::ClaudeCode,
                launch_id: run.launch_id.clone(),
                native_session_id: Some("original-native-session".into()),
            },
            input: "  immutable input 中文🙂\r\n\tsecond line\n".into(),
        }),
        Change::Message(MessageEvent::Append(MessageDraft {
            id: MessageId("question".into()),
            attribution: MessageAttribution {
                task_id: TaskId("task".into()),
                task_revision: 1,
                run: Some(run.clone()),
            },
            direction: MessageDirection::Inbox,
            kind: MessageKind::Question,
            body: "Original Run question".into(),
        })),
    ]
}

#[test]
fn manager_decisions_boundary_two_instances_commit_one_processing_id_and_reopen_history()
-> TestResult {
    let f = BoundaryFixture::new("concurrent")?;
    let first = f.planner()?;
    let second = f.planner()?;
    let request = f.request("same-processing", "one-reply")?;
    let before = f.store.load(&f.id)?;
    let left_request = serde_json::from_value::<ResolveRequest>(request.clone())?;
    let right_request = serde_json::from_value::<ResolveRequest>(request.clone())?;
    let barrier = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let left = scope.spawn(|| {
            barrier.wait();
            first.resolve(left_request)
        });
        let right = scope.spawn(|| {
            barrier.wait();
            second.resolve(right_request)
        });
        [left.join(), right.join()]
    });
    let mut commits = 0;
    for result in results {
        match result.map_err(|_| "resolve worker panicked")? {
            Ok(result) => commits += usize::from(!result.historical),
            Err(error) => assert_eq!(error.code(), "busy"),
        }
    }
    assert_eq!(commits, 1);
    let after = f.store.load(&f.id)?;
    assert_eq!(after.ledger().revision(), before.ledger().revision() + 1);
    assert_eq!(after.ledger().messages().messages().len(), 2);
    assert_eq!(after.ledger().runs(), before.ledger().runs());
    let bytes = fs::read(f.path())?;
    let replay = f.planner()?.resolve(serde_json::from_value(request)?)?;
    assert!(replay.historical && !replay.delivery_attempted);
    assert_eq!(replay.resolved, vec![f.question.clone()]);
    assert_eq!(fs::read(f.path())?, bytes);
    Ok(())
}

#[test]
fn manager_decisions_boundary_new_processing_id_cannot_repeat_resolution_with_another_reply()
-> TestResult {
    let f = BoundaryFixture::new("duplicate")?;
    let request = f.request("original-processing", "original-answer")?;
    let result = f.planner()?.resolve(serde_json::from_value(request)?)?;
    assert!(!result.historical && !result.delivery_attempted);
    let before = fs::read(f.path())?;
    let retry = f.request("new-processing", "smuggled-answer")?;
    let error = f
        .planner()?
        .resolve(serde_json::from_value(retry)?)
        .err()
        .ok_or("processed Inbox cannot trigger another decision")?;
    assert_eq!(error.code(), "conflict");
    assert_eq!(fs::read(f.path())?, before);
    let reopened = f.store.load(&f.id)?;
    assert!(
        !reopened
            .ledger()
            .messages()
            .messages()
            .contains_key(&MessageId("smuggled-answer".into()))
    );
    assert_eq!(reopened.ledger().messages().pending_outbox(32).len(), 1);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_decisions_boundary_failed_atomic_save_keeps_inbox_pending_and_retry_only_saves()
-> TestResult {
    let f = BoundaryFixture::new("save-failure")?;
    let planner = f.planner()?;
    let request = f.request("save-retry", "saved-answer")?;
    let before = fs::read(f.path())?;
    let original = fs::metadata(f.path())?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    let parsed = serde_json::from_value(request.clone())?;
    fs::set_permissions(f.path(), readonly)?;
    let failed = planner.resolve(parsed);
    fs::set_permissions(f.path(), original)?;
    assert_eq!(
        failed.err().ok_or("replacement must fail")?.code(),
        "unavailable"
    );
    assert_eq!(fs::read(f.path())?, before);
    let reopened = f.store.load(&f.id)?;
    assert_eq!(reopened.ledger().messages().pending_inbox(32).len(), 1);
    assert!(reopened.ledger().messages().pending_outbox(32).is_empty());
    let result = f
        .planner()?
        .resolve(serde_json::from_value(request.clone())?)?;
    assert!(!result.historical && !result.delivery_attempted);
    assert_eq!(
        f.store.load(&f.id)?.ledger().runs(),
        reopened.ledger().runs()
    );
    let saved = fs::read(f.path())?;
    assert!(
        f.planner()?
            .resolve(serde_json::from_value(request)?)?
            .historical
    );
    assert_eq!(fs::read(f.path())?, saved);
    Ok(())
}

#[test]
fn manager_decisions_boundary_held_manager_lock_rejects_without_processing_or_answer() -> TestResult
{
    let f = BoundaryFixture::new("busy")?;
    let planner = f.planner()?;
    let request = f.request("busy-processing", "busy-answer")?;
    let before = fs::read(f.path())?;
    let held = f.store.locked(&f.id)?;
    let result = planner.resolve(serde_json::from_value(request)?);
    assert_eq!(result.err().ok_or("Manager lock is held")?.code(), "busy");
    assert_eq!(fs::read(f.path())?, before);
    drop(held);
    Ok(())
}

#[test]
fn manager_decisions_boundary_nested_fields_and_reserved_host_reply_ids_are_rejected() -> TestResult
{
    let f = BoundaryFixture::new("strict")?;
    let base = f.request("strict-processing", "ordinary-answer")?;
    let before = fs::read(f.path())?;
    for pointer in [
        "",
        "/messages/0",
        "/messages/0/attribution",
        "/messages/0/attribution/run",
        "/answers/0",
    ] {
        let mut request = base.clone();
        let object = request
            .pointer_mut(pointer)
            .ok_or("missing request object")?;
        object["evidence"] = json!("caller cannot declare authority");
        assert!(serde_json::from_value::<ResolveRequest>(request).is_err());
    }
    for field in ["manager_id", "root", "changes", "source_event"] {
        let mut request = base.clone();
        request[field] = json!("unexpected caller scope");
        assert!(serde_json::from_value::<ResolveRequest>(request).is_err());
    }
    let mut reserved = base;
    reserved["answers"][0]["reply_id"] = json!("run-receipt-notification:native-receipt:future:1");
    let error = f
        .planner()?
        .resolve(serde_json::from_value(reserved)?)
        .err()
        .ok_or("future host receipt IDs must remain available")?;
    assert_eq!(error.code(), "invalid_request");
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_decisions_boundary_foreign_or_mutated_original_refs_cannot_change_either_manager()
-> TestResult {
    let f = BoundaryFixture::new("scope-original")?;
    let other = BoundaryFixture::new("scope-other")?;
    let before = fs::read(f.path())?;
    let other_before = fs::read(other.path())?;
    let base = f.request("scoped-processing", "scoped-answer")?;
    for invalid in 0..4 {
        let mut request = base.clone();
        match invalid {
            0 => request["messages"][0] = serde_json::to_value(&other.question)?,
            1 => request["messages"][0]["sequence"] = json!(99),
            2 => request["messages"][0]["attribution"]["task_revision"] = json!(2),
            _ => request["messages"][0]["attribution"]["run"]["run_id"] = json!("other-run"),
        }
        assert!(
            f.planner()?
                .resolve(serde_json::from_value(request)?)
                .is_err()
        );
        assert_eq!(fs::read(f.path())?, before);
        assert_eq!(fs::read(other.path())?, other_before);
    }
    Ok(())
}

#[test]
fn manager_decisions_boundary_refreshed_cas_keeps_old_question_and_answer_on_original_revision()
-> TestResult {
    let f = BoundaryFixture::new("old-ref")?;
    let stale = f.request("old-question-processing", "old-question-answer")?;
    let before = f.store.load(&f.id)?;
    f.store.transact(
        &f.id,
        before.revision(),
        DecisionRequest {
            source_event: EventId("new-task-spec".into()),
            operation_id: OperationId("new-task-spec".into()),
            expected_revision: before.ledger().revision(),
            rationale: "new requirements do not rebind the original question".into(),
            changes: vec![Change::ReviseTask {
                id: TaskId("task".into()),
                spec: TaskSpec {
                    objective: "revised objective".into(),
                    scope: "later scope".into(),
                    acceptance: "later checks".into(),
                },
            }],
        },
    )?;
    let revised = fs::read(f.path())?;
    let error = f
        .planner()?
        .resolve(serde_json::from_value(stale)?)
        .err()
        .ok_or("ledger CAS must be refreshed")?;
    assert_eq!(error.code(), "stale_ledger");
    assert_eq!(fs::read(f.path())?, revised);
    let request = f.request("old-question-processing", "old-question-answer")?;
    let result = f
        .planner()?
        .resolve(serde_json::from_value(request.clone())?)?;
    assert_eq!(result.queued_answers[0].attribution, f.question.attribution);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(
        saved.ledger().tasks()[&TaskId("task".into())]
            .revisions
            .len(),
        2
    );
    let answer = &saved.ledger().messages().messages()[&MessageId("old-question-answer".into())];
    assert!(!answer.received);
    assert_eq!(answer.processing, MessageProcessing::Pending);
    assert_eq!(answer.draft.body, "  exact 回答🙂\r\n\tline\n");
    let after = fs::read(f.path())?;
    assert!(
        f.planner()?
            .resolve(serde_json::from_value(request)?)?
            .historical
    );
    assert_eq!(fs::read(f.path())?, after);
    Ok(())
}

#[test]
fn manager_decisions_boundary_canonical_alias_and_copied_registry_have_fixed_independent_scope()
-> TestResult {
    let f = BoundaryFixture::new("canonical-scope")?;
    let alias = FileManagerWorkspaces::at(f.dir.path().join("project").join("..").join("registry"));
    let original = ManagerDecisions::new(&alias, f.id.clone())?;
    let copied_root = f.dir.path().join("copied-registry");
    fs::create_dir(&copied_root)?;
    let copied_path = copied_root.join(format!("{}.json", f.id.as_str()));
    fs::copy(f.path(), &copied_path)?;
    let copied_before = fs::read(&copied_path)?;
    let request = f.request("scope-processing", "scope-answer")?;
    let result = original.resolve(serde_json::from_value(request.clone())?)?;
    assert!(!result.historical && !result.delivery_attempted);
    assert_eq!(fs::read(&copied_path)?, copied_before);
    let original_after = fs::read(f.path())?;
    let copied = ManagerDecisions::new(&FileManagerWorkspaces::at(copied_root), f.id.clone())?;
    let result = copied.resolve(serde_json::from_value(request.clone())?)?;
    assert!(!result.historical && !result.delivery_attempted);
    assert_eq!(fs::read(f.path())?, original_after);
    assert!(
        original
            .resolve(serde_json::from_value(request)?)?
            .historical
    );
    assert_eq!(fs::read(f.path())?, original_after);
    Ok(())
}
