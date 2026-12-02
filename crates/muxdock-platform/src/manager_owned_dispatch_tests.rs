//! Mechanical provenance/stage tests with a synthetic writer; no child or Agent.
use super::*;
use crate::manager_owned_test_fixture::Fixture;
use muxdock_core::manager::{Change, RunId, RunRequest, TaskId, TaskSpec};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};
use std::sync::{Arc, Mutex as TraceMutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Trace {
    bytes: Vec<u8>,
    flushes: usize,
}
struct Writer(Arc<TraceMutex<Trace>>);
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("fixture trace poisoned"))?
            .bytes
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("fixture trace poisoned"))?
            .flushes += 1;
        Ok(())
    }
}
fn writer() -> (Writer, Arc<TraceMutex<Trace>>) {
    let trace = Arc::new(TraceMutex::new(Trace::default()));
    (Writer(Arc::clone(&trace)), trace)
}
fn observed(trace: &TraceMutex<Trace>) -> Result<Trace, Box<dyn std::error::Error>> {
    Ok(trace.lock().map_err(|_| "fixture trace poisoned")?.clone())
}

#[test]
fn manager_owned_input_generic_matching_binding_cannot_address_fresh_intent() -> TestResult {
    for launched in [false, true] {
        let f = Fixture::fresh("persisted fresh input")?;
        if launched {
            f.record_launch()?;
        }
        let (writer, trace) = writer();
        let controller = ControlledInput::new(f.binding.clone(), writer);
        let stamp = controller.automatic_stamp()?;
        let before = f.fingerprint()?;
        let mut encoded = false;
        let result = controller.paste(&f.store, &f.target, &stamp, "fixture readiness", |text| {
            encoded = true;
            Ok(text.as_bytes().to_vec())
        });
        assert!(matches!(result, Err(DispatchError::Blocked(_))));
        assert!(!encoded);
        assert_eq!(observed(&trace)?, Trace::default());
        assert_eq!(f.fingerprint()?, before);
        assert!(
            f.snapshot()?.ledger().runs()[&f.target.run.run_id]
                .native_input
                .is_none()
        );
    }
    Ok(())
}

#[test]
fn manager_owned_input_constructor_alone_is_not_a_persisted_launch() -> TestResult {
    let f = Fixture::fresh("fresh input")?;
    let (writer, trace) = writer();
    // The test can call this crate-private seam; production calls it only after
    // native_session owns the actual child. This fake witness must be insufficient.
    let controller =
        ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &f.record_path()?);
    let stamp = controller.automatic_stamp()?;
    let before = f.fingerprint()?;
    assert!(matches!(
        controller.paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
            .as_bytes()
            .to_vec())),
        Err(DispatchError::Blocked(_))
    ));
    assert_eq!(observed(&trace)?, Trace::default());
    assert_eq!(f.fingerprint()?, before);
    assert!(!f.directory.path().join("receipts").exists());
    Ok(())
}

#[test]
fn manager_owned_input_scope_checks_manager_and_entire_original_run_reference() -> TestResult {
    let f = Fixture::fresh("owned input")?;
    f.record_launch()?;
    for field in 0..4 {
        let mut wrong = f.target.clone();
        match field {
            0 => wrong.manager_id = ManagerId::new("manager-other".into())?,
            1 => wrong.run.run_id = RunId("other".into()),
            2 => wrong.run.task_revision += 1,
            _ => wrong.run.launch_id.push_str("-other"),
        }
        let (writer, trace) = writer();
        let controller =
            ControlledInput::new_owned(f.binding.clone(), writer, &wrong, &f.record_path()?);
        let stamp = controller.automatic_stamp()?;
        let before = f.fingerprint()?;
        assert!(matches!(
            controller.paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
                .as_bytes()
                .to_vec())),
            Err(DispatchError::Blocked(_))
        ));
        assert!(matches!(
            controller.confirm_consumed(&f.store, &f.target, &stamp, "fixture"),
            Err(DispatchError::Blocked(_))
        ));
        let mut encoded = false;
        assert!(matches!(
            controller.submit(&f.store, &f.target, &stamp, || {
                encoded = true;
                Ok(vec![b'\r'])
            }),
            Err(DispatchError::Blocked(_))
        ));
        assert!(!encoded);
        assert_eq!(observed(&trace)?, Trace::default());
        assert_eq!(f.fingerprint()?, before);
    }
    Ok(())
}

#[test]
fn manager_owned_input_matching_launched_scope_preserves_separate_consumption_and_submit()
-> TestResult {
    let input = "  persisted fresh input\r\n\t中文";
    let f = Fixture::fresh(input)?;
    f.record_launch()?;
    let (writer, trace) = writer();
    let controller =
        ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &f.record_path()?);
    let stamp = controller.automatic_stamp()?;
    assert_eq!(
        controller.paste(&f.store, &f.target, &stamp, "fixture readiness", |text| {
            assert_eq!(text, input);
            Ok(text.as_bytes().to_vec())
        })?,
        InputPhase::Written
    );
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(observed(&trace)?.bytes, input.as_bytes());
    controller.confirm_consumed(
        &f.store,
        &f.target,
        &stamp,
        "fixture independently consumed",
    )?;
    assert_eq!(
        controller.submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))?,
        InputPhase::Submitted
    );
    let mut expected = input.as_bytes().to_vec();
    expected.push(b'\r');
    assert_eq!(
        observed(&trace)?,
        Trace {
            bytes: expected,
            flushes: 2
        }
    );
    let saved = f.snapshot()?;
    let run = &saved.ledger().runs()[&f.target.run.run_id];
    assert_eq!(run.origin, RunOrigin::OwnedFreshLocalClaude);
    assert!(run.retired_by.is_none() && !run.started && run.stopped_evidence.is_none());
    let before = observed(&trace)?;
    assert!(
        controller
            .paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
                .as_bytes()
                .to_vec()))
            .is_err()
    );
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(observed(&trace)?, before);
    Ok(())
}

#[test]
fn manager_owned_input_legacy_owned_writer_still_works_but_cannot_switch_runs() -> TestResult {
    let f = Fixture::legacy("legacy original input")?;
    f.record_launch()?;
    let (writer, trace) = writer();
    let controller =
        ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &f.record_path()?);
    let stamp = controller.automatic_stamp()?;
    assert_eq!(
        controller.paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
            .as_bytes()
            .to_vec()))?,
        InputPhase::Written
    );
    assert_eq!(
        f.snapshot()?.ledger().runs()[&f.target.run.run_id].origin,
        RunOrigin::LegacyUnknown
    );
    f.record(
        "stop-and-another-task",
        vec![
            Change::ConfirmStopped {
                run: f.target.run.clone(),
                evidence: "synthetic host stop".into(),
            },
            Change::CreateTask {
                id: TaskId("other-task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "other".into(),
                    scope: "fixture".into(),
                    acceptance: "checks".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: RunId("other-run".into()),
                task_id: TaskId("other-task".into()),
                task_revision: 1,
                location: f.binding.location.clone(),
                session: f.binding.session.clone(),
                input: "must not reach the old owned writer".into(),
            }),
        ],
    )?;
    let mut other = f.target.clone();
    other.run.run_id = RunId("other-run".into());
    let before = f.fingerprint()?;
    assert!(matches!(
        controller.paste(&f.store, &other, &stamp, "fixture", |text| Ok(text
            .as_bytes()
            .to_vec())),
        Err(DispatchError::Blocked(
            "owned controller does not match the original Manager/Run"
        ))
    ));
    assert_eq!(observed(&trace)?.bytes, b"legacy original input");
    assert_eq!(f.fingerprint()?, before);
    assert!(f.retire().is_err()); // Ownership of a live writer never changes legacy preparation origin.
    Ok(())
}

#[test]
fn manager_owned_input_human_reclaim_does_not_manufacture_fresh_provenance() -> TestResult {
    let f = Fixture::fresh("fresh input")?;
    f.record_launch()?;
    let (writer, trace) = writer();
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let before = f.fingerprint()?;
    controller.write_human(b"unattributed human input")?;
    let stamp = controller.reclaim_after_verification("fixture control return")?;
    assert!(matches!(
        controller.paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
            .as_bytes()
            .to_vec())),
        Err(DispatchError::Blocked(_))
    ));
    assert_eq!(observed(&trace)?.bytes, b"unattributed human input");
    assert_eq!(f.fingerprint()?, before);
    assert!(
        f.snapshot()?.ledger().runs()[&f.target.run.run_id]
            .native_input
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_owned_input_retired_intent_and_late_discussion_never_enable_automatic_io() -> TestResult
{
    let f = Fixture::fresh("retired original input")?;
    f.retire()?;
    f.record(
        "late-discussion",
        vec![Change::Message(MessageEvent::Append(MessageDraft {
            id: MessageId("late-inbox".into()),
            attribution: MessageAttribution {
                task_id: TaskId("task".into()),
                task_revision: 1,
                run: Some(f.target.run.clone()),
            },
            direction: MessageDirection::Inbox,
            kind: MessageKind::Question,
            body: "late discussion does not revive a retired intent".into(),
        }))],
    )?;
    for owned in [false, true] {
        let (writer, trace) = writer();
        let controller = if owned {
            ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &f.record_path()?)
        } else {
            ControlledInput::new(f.binding.clone(), writer)
        };
        let stamp = controller.automatic_stamp()?;
        let before = f.fingerprint()?;
        assert!(matches!(
            controller.paste(&f.store, &f.target, &stamp, "fixture", |text| Ok(text
                .as_bytes()
                .to_vec())),
            Err(DispatchError::Blocked(
                "retired Run never permits automatic input"
            ))
        ));
        assert!(matches!(
            controller.confirm_consumed(&f.store, &f.target, &stamp, "fixture"),
            Err(DispatchError::Blocked(
                "retired Run never permits automatic input"
            ))
        ));
        assert!(matches!(
            controller.submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r'])),
            Err(DispatchError::Blocked(
                "retired Run never permits automatic input"
            ))
        ));
        assert_eq!(observed(&trace)?, Trace::default());
        assert_eq!(f.fingerprint()?, before);
    }
    let snapshot = f.snapshot()?;
    let run = &snapshot.ledger().runs()[&f.target.run.run_id];
    assert!(
        run.retired_by.is_some() && run.stopped_evidence.is_none() && !run.native_launch_attempted
    );
    Ok(())
}

#[test]
fn manager_owned_input_copied_registry_cannot_borrow_the_original_writer() -> TestResult {
    for fresh in [false, true] {
        let f = if fresh {
            Fixture::fresh("original input")?
        } else {
            Fixture::legacy("original input")?
        };
        f.record_launch()?;
        let record_path = f.record_path()?;
        let (writer, trace) = writer();
        let controller =
            ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &record_path);
        let stamp = controller.automatic_stamp()?;
        let copied_root = f.directory.path().join("copied-registry");
        std::fs::create_dir(&copied_root)?;
        let copied_path = copied_root.join(record_path.file_name().ok_or("record name missing")?);
        std::fs::copy(&record_path, &copied_path)?;
        let copied = FileManagerWorkspaces::at(copied_root);
        assert_eq!(copied.load(&f.target.manager_id)?, f.snapshot()?);
        let original_before = f.fingerprint()?;
        let copy_before = (
            std::fs::read(&copied_path)?,
            std::fs::metadata(&copied_path)?.modified()?,
        );
        let mut encoded = false;
        assert!(matches!(
            controller.paste(&copied, &f.target, &stamp, "fixture", |text| {
                encoded = true;
                Ok(text.as_bytes().to_vec())
            }),
            Err(DispatchError::Blocked(
                "owned controller does not match the original Manager record path"
            ))
        ));
        assert!(!encoded);
        assert!(matches!(
            controller.confirm_consumed(&copied, &f.target, &stamp, "fixture"),
            Err(DispatchError::Blocked(
                "owned controller does not match the original Manager record path"
            ))
        ));
        assert!(matches!(
            controller.submit(&copied, &f.target, &stamp, || {
                encoded = true;
                Ok(vec![b'\r'])
            }),
            Err(DispatchError::Blocked(
                "owned controller does not match the original Manager record path"
            ))
        ));
        assert!(!encoded);
        assert_eq!(observed(&trace)?, Trace::default());
        assert_eq!(f.fingerprint()?, original_before);
        assert_eq!(
            (
                std::fs::read(&copied_path)?,
                std::fs::metadata(&copied_path)?.modified()?
            ),
            copy_before
        );
    }
    Ok(())
}

#[test]
fn manager_owned_input_original_registry_alias_survives_atomic_record_replacement() -> TestResult {
    for fresh in [false, true] {
        let f = if fresh {
            Fixture::fresh("original input")?
        } else {
            Fixture::legacy("original input")?
        };
        f.record_launch()?;
        let record_path = f.record_path()?;
        let (writer, trace) = writer();
        let controller =
            ControlledInput::new_owned(f.binding.clone(), writer, &f.target, &record_path);
        let stamp = controller.automatic_stamp()?;
        // Existing project/.. gives a different spelling of the same registry.
        // This is ordinary canonicalization, not an external replacement lease.
        let alias = FileManagerWorkspaces::at(
            f.directory
                .path()
                .join("project")
                .join("..")
                .join("registry"),
        );
        assert_ne!(alias.root(), f.store.root());
        assert_eq!(
            alias.locked(&f.target.manager_id)?.record_path(),
            record_path
        );
        assert_eq!(
            controller.paste(&alias, &f.target, &stamp, "fixture", |text| Ok(text
                .as_bytes()
                .to_vec()))?,
            InputPhase::Written
        );
        controller.confirm_consumed(&f.store, &f.target, &stamp, "fixture separately consumed")?;
        assert_eq!(
            controller.submit(&alias, &f.target, &stamp, || Ok(vec![b'\r']))?,
            InputPhase::Submitted
        );
        assert_eq!(f.record_path()?, record_path);
        assert_eq!(
            observed(&trace)?,
            Trace {
                bytes: b"original input\r".to_vec(),
                flushes: 2
            }
        );
        assert_eq!(
            f.snapshot()?.ledger().runs()[&f.target.run.run_id]
                .native_input
                .as_ref()
                .ok_or("input missing")?
                .phase,
            InputPhase::Submitted
        );
    }
    Ok(())
}
