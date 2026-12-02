use super::*;
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};

fn cancel(f: &Fixture) -> Change {
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId("cancel".into()),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(f.target.run.clone()),
        },
        direction: MessageDirection::Outbox,
        kind: MessageKind::CancelRequest,
        body: "Stop the original execution when safe.".into(),
    }))
}

#[test]
fn manager_cancellation_saved_before_paste_prevents_bytes_and_reopen_never_renews_permission()
-> TestResult {
    let f = Fixture::new("only persisted input")?;
    f.commit(vec![cancel(&f)])?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    assert!(
        controller
            .paste(
                &f.store,
                &f.target,
                &controller.automatic_stamp()?,
                "fixture readiness",
                |text| Ok(text.as_bytes().to_vec())
            )
            .is_err()
    );
    assert!(trace.lock().map_err(|_| "trace poisoned")?.bytes.is_empty());
    assert_eq!(f.phase()?, None);
    let restored = FileManagerWorkspaces::at(f.store.root()).load(&f.target.manager_id)?;
    assert!(
        restored
            .ledger()
            .messages()
            .has_cancellation(&f.target.run.run_id)
    );
    assert!(
        restored.ledger().runs()[&f.target.run.run_id]
            .stopped_evidence
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_cancellation_between_paste_and_submit_saves_consumption_but_never_sends_enter()
-> TestResult {
    let f = Fixture::new("exact committed input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    controller.paste(&f.store, &f.target, &stamp, "fixture readiness", |text| {
        Ok(text.as_bytes().to_vec())
    })?;
    f.commit(vec![cancel(&f)])?;
    controller.confirm_consumed(
        &f.store,
        &f.target,
        &stamp,
        "late independent fixture consumption",
    )?;
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(b"\r".to_vec()))
            .is_err()
    );
    assert_eq!(
        trace.lock().map_err(|_| "trace poisoned")?.bytes,
        b"exact committed input"
    );
    assert_eq!(f.phase()?, Some(InputPhase::Consumed));
    Ok(())
}

#[test]
fn manager_cancellation_busy_is_not_a_saved_request_and_retry_only_persists_the_intent()
-> TestResult {
    let f = Fixture::new("fixture")?;
    let lock = f.store.locked(&f.target.manager_id)?;
    assert!(matches!(
        f.commit(vec![cancel(&f)]),
        Err(ManagerStoreError::Busy)
    ));
    assert!(
        !f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .has_cancellation(&f.target.run.run_id)
    );
    drop(lock);
    f.commit(vec![cancel(&f)])?;
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(
        saved
            .ledger()
            .messages()
            .has_cancellation(&f.target.run.run_id)
    );
    assert!(
        saved.ledger().runs()[&f.target.run.run_id]
            .native_input
            .is_none()
    );
    assert!(!saved.ledger().runs()[&f.target.run.run_id].native_launch_attempted);
    Ok(())
}

#[test]
fn manager_cancellation_after_unlink_preserves_original_scope_and_blocks_ordinary_outbox()
-> TestResult {
    let f = Fixture::new("fixture")?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    f.commit(vec![cancel(&f)])?;
    let Change::Message(MessageEvent::Append(mut ordinary)) = cancel(&f) else {
        return Err("fixture cancel is not a message".into());
    };
    ordinary.id = MessageId("ordinary".into());
    ordinary.kind = MessageKind::FollowUp { previous: None };
    assert!(
        f.commit(vec![Change::Message(MessageEvent::Append(ordinary))])
            .is_err()
    );
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(
        saved
            .ledger()
            .messages()
            .has_cancellation(&f.target.run.run_id)
    );
    assert!(
        saved.ledger().runs()[&f.target.run.run_id]
            .stopped_evidence
            .is_none()
    );
    Ok(())
}
