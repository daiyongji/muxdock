use super::*;
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};
use muxdock_core::manager_workspace::{NativeLaunchBudget, WorkspaceError};

#[test]
fn manager_native_admission_budget_blocks_before_inbox_or_spawn_and_failed_attempt_stays_charged()
-> TestResult {
    let mut f = Fixture::new()?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(0),
        }],
        &f.catalog,
    )?;
    f.target.configuration_revision = 2;
    assert!(matches!(
        f.failed_launch(),
        Err(DispatchError::Store(ManagerStoreError::Workspace(
            WorkspaceError::LocalNativeLaunchBudgetExceeded {
                limit: 0,
                attempted: 0,
                requested: 1
            }
        )))
    ));
    assert!(!f.run()?.native_launch_attempted);
    assert!(!f.dir.path().join("receipts").exists());
    f.store.revise(
        &f.target.manager_id,
        2,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(1),
        }],
        &f.catalog,
    )?;
    f.target.configuration_revision = 3;
    // The test program does not exist. Its failed spawn must retain the saved attempt.
    assert!(f.failed_launch().is_err());
    assert!(f.run()?.native_launch_attempted);
    let reopened = FileManagerWorkspaces::at(f.store.root()).load(&f.target.manager_id)?;
    assert_eq!(reopened.local_native_launch_attempts(), 1);
    assert_eq!(
        reopened.native_launch_budget(),
        NativeLaunchBudget::Limited(1)
    );
    assert!(f.failed_launch().is_err());
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .local_native_launch_attempts(),
        1
    );
    Ok(())
}

#[test]
fn manager_native_admission_cancellation_blocks_before_inbox_or_launch_attempt() -> TestResult {
    let f = Fixture::new()?;
    f.commit(vec![Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId("cancel-before-open".into()),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(f.target.run.clone()),
        },
        direction: MessageDirection::Outbox,
        kind: MessageKind::CancelRequest,
        body: "Do not launch this original Run.".into(),
    }))])?;
    assert!(f.failed_launch().is_err());
    assert!(!f.run()?.native_launch_attempted);
    assert!(!f.dir.path().join("receipts").exists());
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}
