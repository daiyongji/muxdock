//! Real persistence and restart boundaries for Manager messages.
use super::*;
use crate::manager_workspace_store::FileManagerWorkspaces;
use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, OperationId, TaskId, TaskSpec,
};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    MessageProcessing, MessageRef,
};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::parse_catalog;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn decision(revision: u64, event: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(format!("op-{event}")),
        expected_revision: revision,
        rationale: "persistent message fixture".into(),
        changes,
    }
}

fn task() -> Change {
    Change::CreateTask {
        id: TaskId("task".into()),
        goal_id: None,
        project_id: "project".into(),
        spec: TaskSpec {
            objective: "deliver".into(),
            scope: "fixture".into(),
            acceptance: "checks".into(),
        },
    }
}

fn draft(id: &str, direction: MessageDirection) -> MessageDraft {
    MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: None,
        },
        direction,
        kind: MessageKind::Question,
        body: "  exact 中文 question\n".into(),
    }
}

fn resolve(revision: u64, reference: &MessageRef) -> DecisionRequest {
    let mut answer = draft("answer", MessageDirection::Outbox);
    answer.kind = MessageKind::Answer {
        question: reference.id.clone(),
    };
    decision(
        revision,
        "resolve-question",
        vec![
            Change::Message(MessageEvent::Append(answer)),
            Change::Message(MessageEvent::ResolveInbox {
                messages: vec![reference.clone()],
            }),
        ],
    )
}

fn fixture(path: &Path) -> Result<(FileManagerLedger, MessageRef), ManagerStoreError> {
    let store = FileManagerLedger::at(path);
    store.transact(decision(
        0,
        "receive",
        vec![
            task(),
            Change::Message(MessageEvent::Append(draft(
                "question",
                MessageDirection::Inbox,
            ))),
        ],
    ))?;
    let reference = store.load()?.messages().messages()[&MessageId("question".into())].reference();
    Ok((store, reference))
}

#[test]
fn manager_messages_registered_reopen_restores_read_but_unprocessed_inbox_and_atomic_reply()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("registry");
    let store = FileManagerWorkspaces::at(&root);
    let manager = store.create(ManagerSettings {
        name: "fixture".into(),
        workspace: dir.path().join("workspace"),
        agent: Agent::Codex,
    })?;
    let id = manager.id().clone();
    let catalog = parse_catalog(
        "version = 2\n[[project]]\nid = 'project'\nname = 'fixture'\npath = '/project'\ntarget = 'local'\n",
    )?;
    store.revise(
        &id,
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &catalog,
    )?;
    store.transact(
        &id,
        1,
        decision(
            0,
            "receive",
            vec![
                task(),
                Change::Message(MessageEvent::Append(draft(
                    "question",
                    MessageDirection::Inbox,
                ))),
            ],
        ),
    )?;
    let snapshot = store.load(&id)?;
    let read = snapshot.ledger().messages().read_inbox(0, 10);
    assert_eq!(read.len(), 1);
    let reference = read[0].reference();
    drop(snapshot);
    drop(store);
    let reopened = FileManagerWorkspaces::at(&root);
    assert_eq!(
        reopened
            .load(&id)?
            .ledger()
            .messages()
            .pending_inbox(10)
            .len(),
        1
    );
    let request = resolve(1, &reference);
    let receipt = reopened.transact(&id, 1, request.clone())?;
    assert!(receipt.actions.is_empty());
    let restored = FileManagerWorkspaces::at(&root).load(&id)?;
    assert!(restored.ledger().messages().pending_inbox(10).is_empty());
    assert_eq!(restored.ledger().messages().pending_outbox(10).len(), 1);
    assert_eq!(
        restored.ledger().messages().messages()[&reference.id].processing,
        MessageProcessing::Resolved {
            source_event: EventId("resolve-question".into())
        }
    );
    assert_eq!(reopened.transact(&id, 1, request)?, receipt);
    assert_eq!(reopened.load(&id)?.ledger().messages().messages().len(), 2);
    Ok(())
}

#[test]
fn manager_messages_serialization_failure_returns_no_processing_receipt_and_reopens_pending()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger.json");
    let (store, reference) = fixture(&path)?;
    let before = fs::read(&path)?;
    let mut oversized = resolve(1, &reference);
    oversized.rationale = "x".repeat(MAX_LEDGER_BYTES);
    assert!(matches!(
        store.transact(oversized),
        Err(ManagerStoreError::TooLarge)
    ));
    assert_eq!(fs::read(&path)?, before);
    let restored = FileManagerLedger::at(&path).load()?;
    assert_eq!(restored.messages().pending_inbox(10).len(), 1);
    assert!(restored.messages().pending_outbox(10).is_empty());
    assert!(
        restored
            .decision(&EventId("resolve-question".into()))
            .is_none()
    );
    let saved = store.transact(resolve(1, &reference))?;
    assert!(saved.actions.is_empty());
    assert_eq!(store.load()?.messages().messages().len(), 2);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_messages_failed_atomic_replace_preserves_pending_inbox_then_retries_only_the_save()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger.json");
    let (store, reference) = fixture(&path)?;
    let before = fs::read(&path)?;
    let original_permissions = fs::metadata(&path)?.permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let outcome = store.transact(resolve(1, &reference));
    fs::set_permissions(&path, original_permissions)?;
    assert!(matches!(outcome, Err(ManagerStoreError::Io(_))));
    assert_eq!(fs::read(&path)?, before);
    drop(store);
    let reopened = FileManagerLedger::at(&path);
    assert_eq!(reopened.load()?.messages().pending_inbox(10).len(), 1);
    assert!(reopened.load()?.messages().pending_outbox(10).is_empty());
    let receipt = reopened.transact(resolve(1, &reference))?;
    assert!(receipt.actions.is_empty());
    let committed = fs::read(&path)?;
    assert_eq!(reopened.transact(resolve(1, &reference))?, receipt);
    assert_eq!(fs::read(&path)?, committed);
    assert_eq!(
        reopened.load()?.messages().messages()[&MessageId("answer".into())].sequence,
        2
    );
    Ok(())
}
