use super::*;
use crate::manager::{
    Agent, DecisionRequest, Delivery, EventId, ExecutionHost, LocationSnapshot, ManagerLedger,
    OperationId, RunId, RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use crate::manager_dispatch::{ControlStamp, InputPhase};
use crate::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn identity(inode: u64) -> LocalDirectoryIdentity {
    LocalDirectoryIdentity {
        canonical_at_claim: format!("/captured/directory-{inode}"),
        object: LocalDirectoryObject::Unix { device: 7, inode },
    }
}
fn reference(id: &str) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: 1,
        launch_id: format!("launch-{id}"),
    }
}
fn bind(id: &str, inode: u64) -> Change {
    Change::BindLocalDirectory {
        run: reference(id),
        identity: identity(inode),
    }
}
fn launch(id: &str) -> Change {
    Change::BeginNativeLaunch { run: reference(id) }
}
fn control() -> ControlStamp {
    ControlStamp {
        controller_id: "fixture-controller".into(),
        generation: 1,
    }
}
fn input(id: &str, event: NativeInputEvent) -> Change {
    Change::NativeInput {
        run: reference(id),
        event,
    }
}
fn begin(id: &str) -> Change {
    input(
        id,
        NativeInputEvent::Begin {
            control: control(),
            readiness_evidence: "fixture editor only".into(),
        },
    )
}
fn consumed(id: &str) -> Vec<Change> {
    vec![
        begin(id),
        input(id, NativeInputEvent::Written { control: control() }),
        input(
            id,
            NativeInputEvent::Consumed {
                control: control(),
                evidence: "fixture consumption".into(),
            },
        ),
    ]
}
fn apply(ledger: &mut ManagerLedger, event: &str, changes: Vec<Change>) -> Result<(), LedgerError> {
    ledger.transact(DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(event.into()),
        expected_revision: ledger.revision(),
        rationale: "directory record fixture".into(),
        changes,
    })?;
    Ok(())
}
fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    let mut changes = Vec::new();
    for (id, host) in [
        ("a", ExecutionHost::Local),
        ("b", ExecutionHost::Local),
        (
            "remote",
            ExecutionHost::Ssh {
                host_id: "ssh-host".into(),
            },
        ),
    ] {
        changes.push(Change::CreateTask {
            id: TaskId(id.into()),
            goal_id: None,
            project_id: format!("project-{id}"),
            spec: TaskSpec {
                objective: "fixture".into(),
                scope: "original".into(),
                acceptance: "checks".into(),
            },
        });
        changes.push(Change::PrepareRun(RunRequest {
            id: RunId(id.into()),
            task_id: TaskId(id.into()),
            task_revision: 1,
            location: LocationSnapshot {
                location_id: format!("location-{id}"),
                version: 1,
                host,
                directory: format!("/requested/{id}"),
            },
            session: SessionSnapshot {
                agent: Agent::ClaudeCode,
                launch_id: format!("launch-{id}"),
                native_session_id: Some(format!("native-{id}")),
            },
            input: format!("immutable input for {id}"),
        }));
    }
    apply(&mut ledger, "setup", changes)?;
    Ok(ledger)
}

#[test]
fn manager_directory_first_launch_binding_reopens_and_replay_does_not_rebind_or_emit_action()
-> TestResult {
    let mut ledger = fixture()?;
    let original = ledger.runs()[&RunId("a".into())].clone();
    apply(&mut ledger, "bound-start", vec![bind("a", 1), launch("a")])?;
    let run = &ledger.runs()[&RunId("a".into())];
    assert_eq!(run.local_directory, Some(identity(1)));
    assert!(run.native_launch_attempted && !run.started && run.stopped_evidence.is_none());
    assert_eq!(run.location, original.location);
    assert_eq!(run.session, original.session);
    assert_eq!(run.input, original.input);
    let receipt = ledger
        .decision(&EventId("bound-start".into()))
        .ok_or("missing decision")?;
    assert!(receipt.actions.is_empty());
    let before = ledger.clone();
    apply(&mut ledger, "bound-start", vec![bind("a", 99), begin("a")])?;
    assert_eq!(ledger, before);
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(encoded["version"], 9);
    assert_eq!(serde_json::from_value::<ManagerLedger>(encoded)?, ledger);
    Ok(())
}

#[test]
fn manager_directory_binding_requires_exactly_one_later_first_start_in_the_same_decision()
-> TestResult {
    for changes in [
        vec![bind("a", 1)],
        vec![bind("a", 1), launch("b")],
        vec![launch("a"), bind("a", 1)],
        vec![bind("a", 1), launch("a"), begin("a")],
        vec![
            bind("a", 1),
            Change::RecordDelivery {
                run_id: RunId("a".into()),
                delivery: Delivery::Sending,
            },
        ],
        vec![
            bind("a", 1),
            input("a", NativeInputEvent::BeginSubmit { control: control() }),
        ],
    ] {
        let mut ledger = fixture()?;
        let before = ledger.clone();
        assert!(apply(&mut ledger, "invalid-pair", changes).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_directory_binding_rejects_remote_foreign_and_already_attempted_runs() -> TestResult {
    let mut ledger = fixture()?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "remote",
            vec![bind("remote", 1), launch("remote")]
        )
        .is_err()
    );
    let mut wrong = reference("a");
    wrong.launch_id = "foreign".into();
    assert!(
        apply(
            &mut ledger,
            "foreign",
            vec![
                Change::BindLocalDirectory {
                    run: wrong.clone(),
                    identity: identity(1)
                },
                Change::BeginNativeLaunch { run: wrong }
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    for prior in [
        launch("a"),
        begin("a"),
        Change::RecordDelivery {
            run_id: RunId("a".into()),
            delivery: Delivery::Sending,
        },
        Change::ConfirmStopped {
            run: reference("a"),
            evidence: "fixture independent stop".into(),
        },
    ] {
        let mut ledger = fixture()?;
        apply(&mut ledger, "old-attempt", vec![prior])?;
        let before = ledger.clone();
        assert!(apply(&mut ledger, "no-backfill", vec![bind("a", 1), launch("a")]).is_err());
        assert_eq!(ledger, before);
    }
    apply(&mut ledger, "first", vec![bind("a", 1), launch("a")])?;
    let before = ledger.clone();
    assert!(apply(&mut ledger, "no-rebind", vec![bind("a", 2), begin("a")]).is_err());
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_directory_first_writing_can_bind_and_completion_report_cancel_and_stop_keep_identity()
-> TestResult {
    let mut ledger = fixture()?;
    apply(&mut ledger, "bound-writing", vec![bind("a", 1), begin("a")])?;
    assert!(!ledger.runs()[&RunId("a".into())].native_launch_attempted);
    assert_eq!(
        ledger.runs()[&RunId("a".into())]
            .native_input
            .as_ref()
            .ok_or("missing input")?
            .phase,
        InputPhase::Writing
    );
    apply(
        &mut ledger,
        "complete-input",
        vec![
            input("a", NativeInputEvent::Written { control: control() }),
            input(
                "a",
                NativeInputEvent::Consumed {
                    control: control(),
                    evidence: "exact fixture".into(),
                },
            ),
            input("a", NativeInputEvent::BeginSubmit { control: control() }),
            input("a", NativeInputEvent::Submitted { control: control() }),
            Change::Started {
                run: reference("a"),
            },
            Change::Report {
                run: reference("a"),
                report: "fixture result".into(),
            },
        ],
    )?;
    apply(
        &mut ledger,
        "cancel-request",
        vec![Change::Message(MessageEvent::Append(MessageDraft {
            id: MessageId("cancel".into()),
            attribution: MessageAttribution {
                task_id: TaskId("a".into()),
                task_revision: 1,
                run: Some(reference("a")),
            },
            direction: MessageDirection::Outbox,
            kind: MessageKind::CancelRequest,
            body: "cancel request only".into(),
        }))],
    )?;
    assert_eq!(
        ledger.runs()[&RunId("a".into())].local_directory,
        Some(identity(1))
    );
    assert!(ledger.runs()[&RunId("a".into())].stopped_evidence.is_none());
    apply(
        &mut ledger,
        "trusted-stop",
        vec![Change::ConfirmStopped {
            run: reference("a"),
            evidence: "fixture independent cessation".into(),
        }],
    )?;
    let run = &ledger.runs()[&RunId("a".into())];
    assert!(run.stopped_evidence.is_some());
    assert_eq!(run.local_directory, Some(identity(1)));
    Ok(())
}

#[test]
fn manager_directory_v9_requires_claim_for_every_local_start_but_does_not_claim_ssh_support()
-> TestResult {
    for start in [
        launch("b"),
        begin("b"),
        Change::RecordDelivery {
            run_id: RunId("b".into()),
            delivery: Delivery::Sending,
        },
    ] {
        let mut ledger = fixture()?;
        apply(&mut ledger, "activate-v9", vec![bind("a", 1), launch("a")])?;
        let before = ledger.clone();
        assert!(apply(&mut ledger, "unscoped-start", vec![start]).is_err());
        assert_eq!(ledger, before);
    }
    let mut ledger = fixture()?;
    apply(&mut ledger, "legacy-consumed", consumed("b"))?;
    apply(&mut ledger, "activate-v9", vec![bind("a", 1), launch("a")])?;
    assert!(
        apply(
            &mut ledger,
            "unscoped-submit",
            vec![input(
                "b",
                NativeInputEvent::BeginSubmit { control: control() }
            )]
        )
        .is_err()
    );
    // Core leaves prior remote semantics intact; the local platform port rejects unsupported hosts.
    apply(&mut ledger, "remote-history", vec![launch("remote")])?;
    assert!(
        ledger.runs()[&RunId("remote".into())]
            .local_directory
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_directory_first_v9_batch_catches_unclaimed_start_before_binding_another_run()
-> TestResult {
    for reverse in [false, true] {
        let mut ledger = fixture()?;
        let before = ledger.clone();
        let changes = if reverse {
            vec![bind("a", 1), launch("a"), launch("b")]
        } else {
            vec![launch("b"), bind("a", 1), launch("a")]
        };
        assert!(apply(&mut ledger, "mixed-start", changes).is_err());
        assert_eq!(ledger, before);
    }
    let mut ledger = fixture()?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "start-then-revise",
            vec![
                bind("a", 1),
                launch("a"),
                Change::ReviseTask {
                    id: TaskId("a".into()),
                    spec: TaskSpec {
                        objective: "new".into(),
                        scope: "new".into(),
                        acceptance: "new".into()
                    }
                }
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_directory_legacy_late_facts_are_not_discarded_after_v9_activation() -> TestResult {
    let mut written = fixture()?;
    apply(&mut written, "legacy-writing", vec![begin("b")])?;
    apply(&mut written, "activate-v9", vec![bind("a", 1), launch("a")])?;
    apply(
        &mut written,
        "late-facts",
        vec![
            input("b", NativeInputEvent::Written { control: control() }),
            input(
                "b",
                NativeInputEvent::Consumed {
                    control: control(),
                    evidence: "late original observation".into(),
                },
            ),
            input(
                "b",
                NativeInputEvent::Uncertain {
                    reason: "original uncertainty".into(),
                },
            ),
        ],
    )?;
    assert_eq!(
        written.runs()[&RunId("b".into())]
            .native_input
            .as_ref()
            .ok_or("missing input")?
            .phase,
        InputPhase::Uncertain
    );
    let mut submitted = fixture()?;
    let mut stages = consumed("b");
    stages.push(input(
        "b",
        NativeInputEvent::BeginSubmit { control: control() },
    ));
    apply(&mut submitted, "legacy-submitting", stages)?;
    apply(
        &mut submitted,
        "activate-v9",
        vec![bind("a", 1), launch("a")],
    )?;
    apply(
        &mut submitted,
        "late-submitted",
        vec![
            input("b", NativeInputEvent::Submitted { control: control() }),
            Change::Started {
                run: reference("b"),
            },
            Change::Report {
                run: reference("b"),
                report: "original result".into(),
            },
        ],
    )?;
    assert!(submitted.runs()[&RunId("b".into())].report.is_some());
    assert!(
        submitted.runs()[&RunId("b".into())]
            .local_directory
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_directory_object_key_is_independent_of_names_and_shape_validation_is_strict()
-> TestResult {
    let first = identity(1);
    let renamed = LocalDirectoryIdentity {
        canonical_at_claim: "/renamed/same-object".into(),
        ..first.clone()
    };
    assert!(first.same_object(&renamed));
    assert!(!first.same_object(&LocalDirectoryIdentity {
        canonical_at_claim: first.canonical_at_claim.clone(),
        object: LocalDirectoryObject::Unix {
            device: 7,
            inode: 2
        }
    }));
    let windows = LocalDirectoryIdentity {
        canonical_at_claim: r"\\?\C:\fixture".into(),
        object: LocalDirectoryObject::Windows {
            volume_serial_number: 5,
            file_id: [9; 16],
        },
    };
    assert!(windows.validate().is_ok());
    for path in ["relative/path", "", "/bad\0path"] {
        let invalid = LocalDirectoryIdentity {
            canonical_at_claim: path.into(),
            ..first.clone()
        };
        assert!(invalid.validate().is_err());
    }
    let mut json = serde_json::to_value(windows)?;
    json["trusted_origin"] = serde_json::json!(true);
    assert!(serde_json::from_value::<LocalDirectoryIdentity>(json).is_err());
    Ok(())
}

#[test]
fn manager_directory_v9_rejects_downgrades_and_old_v1_to_v8_history_remains_unscoped() -> TestResult
{
    let original = fixture()?;
    let encoded = serde_json::to_value(&original)?;
    assert_eq!(encoded["version"], 1);
    for version in 1..9 {
        let mut legacy = encoded.clone();
        legacy["version"] = version.into();
        let mut restored: ManagerLedger = serde_json::from_value(legacy)?;
        assert_eq!(restored, original);
        apply(&mut restored, "legacy-first-start", vec![launch("a")])?;
        assert!(
            restored.runs()[&RunId("a".into())]
                .local_directory
                .is_none()
        );
        assert_eq!(serde_json::to_value(restored)?["version"], 3);
    }
    let mut ledger = original;
    apply(&mut ledger, "bound-start", vec![bind("a", 1), launch("a")])?;
    let encoded = serde_json::to_value(&ledger)?;
    for version in 1..9 {
        let mut old = encoded.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    Ok(())
}

#[test]
fn manager_directory_start_and_stop_cannot_publish_a_released_claim_before_the_real_operation()
-> TestResult {
    for first_start in [launch("a"), begin("a")] {
        let mut ledger = fixture()?;
        let before = ledger.clone();
        assert!(
            apply(
                &mut ledger,
                "start-and-stop",
                vec![
                    bind("a", 1),
                    first_start,
                    Change::ConfirmStopped {
                        run: reference("a"),
                        evidence: "premature stop claim".into()
                    }
                ]
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let mut ledger = fixture()?;
    apply(&mut ledger, "bound-start", vec![bind("a", 1), launch("a")])?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "paste-and-stop",
            vec![
                begin("a"),
                Change::ConfirmStopped {
                    run: reference("a"),
                    evidence: "premature stop claim".into()
                }
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}
