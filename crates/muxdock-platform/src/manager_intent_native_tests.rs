//! New owned intent construction exercised with an actual owned non-Agent child.

use super::*;
use crate::manager_intents::{IntentPreparation, PrepareLocalClaudeIntent, prepare_local_claude};
use muxdock_core::manager::RunOrigin;
use std::time::{Duration, Instant};

fn owned_intent_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let mut f = Fixture::new()?;
    f.commit(vec![Change::CreateTask {
        id: TaskId("owned-task".into()),
        goal_id: None,
        project_id: "project".into(),
        spec: TaskSpec {
            objective: "owned intent fixture".into(),
            scope: "temporary project only".into(),
            acceptance: "recorded origin and owned input".into(),
        },
    }])?;
    let saved = f.store.load(&f.target.manager_id)?;
    let result = prepare_local_claude(
        &f.store,
        &f.catalog,
        PrepareLocalClaudeIntent {
            manager_id: f.target.manager_id.clone(),
            configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            task_id: TaskId("owned-task".into()),
            task_revision: 1,
            input: "owned-intent-fixture".into(),
            source_event: EventId("host-owned-intent".into()),
            operation_id: OperationId("host-owned-intent".into()),
        },
    )?;
    let IntentPreparation::Committed { run, .. } = result else {
        return Err("fixture preparation unexpectedly replayed".into());
    };
    f.target.run = run;
    assert_eq!(f.run()?.origin, RunOrigin::OwnedFreshLocalClaude);
    assert!(!f.dir.path().join("receipts").exists());
    assert!(!f.dir.path().join("native-config").exists());
    // Existing empty legacy flags are never upgraded by preparing another intent.
    let current = f.store.load(&f.target.manager_id)?;
    assert_eq!(
        current.ledger().runs()[&RunId("run".into())].origin,
        RunOrigin::LegacyUnknown
    );
    Ok(f)
}

fn wait_for_owned_identity(session: &LocalClaudeSession) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = session.inspect()?;
        if view.binding_verified {
            return Ok(());
        }
        if !view.alive || Instant::now() >= deadline {
            return Err(format!(
                "owned fixture identity was not observed; alive={}, deadline_reached={}, binding_error={:?}, output_bytes={}, reader_error={:?}, hook_error_present={}",
                view.alive, Instant::now() >= deadline, view.binding_error, view.output_bytes, view.reader_error, view.hook_error.is_some()
            ).into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn close_owned_fixture(session: LocalClaudeSession) -> TestResult {
    let child = Arc::clone(&session.guard.pty);
    drop(session);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child
            .lock()
            .map_err(|_| "owned child lock poisoned")?
            .try_wait()?
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("owned fixture exit was not observed".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn manager_intent_native_owned_constructor_writes_only_after_launch_barrier() -> TestResult {
    let f = owned_intent_fixture()?;
    let before = f.run()?;
    assert!(!before.native_launch_attempted && before.native_input.is_none());
    assert!(before.local_directory.is_none() && before.retired_by.is_none());

    let session = open_owned_fixture(&f)?;
    wait_for_owned_identity(&session)?;
    let launched = f.run()?;
    assert!(launched.native_launch_attempted && launched.local_directory.is_some());
    assert_eq!(launched.origin, RunOrigin::OwnedFreshLocalClaude);
    let stamp = session.automatic_stamp()?;
    session.paste(
        &f.store,
        &stamp,
        "synthetic owned fixture input context, not native Agent evidence",
        |text, _| {
            assert_eq!(text, "owned-intent-fixture");
            Ok(text.as_bytes().to_vec())
        },
    )?;
    let written = f.run()?;
    assert_eq!(
        written.native_input.as_ref().ok_or("missing input")?.phase,
        InputPhase::Written
    );
    assert!(!written.started && written.report.is_none());
    assert!(written.stopped_evidence.is_none() && written.retired_by.is_none());
    assert!(
        f.commit(vec![Change::RetireUnattemptedRun {
            run: f.target.run.clone(),
        }])
        .is_err()
    );
    assert_eq!(f.run()?, written);
    close_owned_fixture(session)?;
    assert_eq!(
        f.run()?,
        written,
        "exit is neither retirement nor cessation"
    );
    Ok(())
}

#[test]
fn manager_intent_native_retired_preparation_cannot_reach_launch_or_inbox() -> TestResult {
    let f = owned_intent_fixture()?;
    let original_input = f.run()?.input;
    f.commit(vec![Change::RetireUnattemptedRun {
        run: f.target.run.clone(),
    }])?;
    let retired = f.store.load(&f.target.manager_id)?;
    let run = &retired.ledger().runs()[&f.target.run.run_id];
    assert!(run.retired_by.is_some() && run.stopped_evidence.is_none());
    assert_eq!(run.input, original_input);
    assert!(!run.native_launch_attempted && run.local_directory.is_none());
    assert!(f.failed_launch().is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, retired);
    assert!(!f.dir.path().join("receipts").exists());
    Ok(())
}
