//! Automated hook/state integration. Payloads here are fixtures, not real Agent evidence.
use super::*;
use crate::manager_claude_hooks::{ClaudeHooks, HookEvent, HookPayload};
use muxdock_core::manager_dispatch::NativeInputEvent;
use muxdock_core::manager_observation::ClaudeTurnEvent;
use std::io::Read;
use std::net::TcpStream;

fn setup(
    input: &str,
) -> Result<(Fixture, NativeReceiptInbox, ClaudeHooks, ControlStamp), Box<dyn std::error::Error>> {
    let f = Fixture::with_input(input)?;
    f.commit(vec![Change::BeginNativeLaunch {
        run: f.target.run.clone(),
    }])?;
    let inbox = f.inbox()?;
    let run = f.run()?;
    let hooks = ClaudeHooks::start(
        InputBinding {
            location: run.location,
            session: run.session,
        },
        &f.target,
        inbox.directory(),
    )?;
    let control = ControlStamp {
        controller_id: "test-controller".into(),
        generation: 1,
    };
    Ok((f, inbox, hooks, control))
}

fn stages(f: &Fixture, control: &ControlStamp, through: InputPhase) -> TestResult {
    for (phase, event) in [
        (
            InputPhase::Writing,
            NativeInputEvent::Begin {
                control: control.clone(),
                readiness_evidence: "fixture host readiness".into(),
            },
        ),
        (
            InputPhase::Written,
            NativeInputEvent::Written {
                control: control.clone(),
            },
        ),
        (
            InputPhase::Consumed,
            NativeInputEvent::Consumed {
                control: control.clone(),
                evidence: "fixture host exact editor".into(),
            },
        ),
        (
            InputPhase::Submitting,
            NativeInputEvent::BeginSubmit {
                control: control.clone(),
            },
        ),
        (
            InputPhase::Submitted,
            NativeInputEvent::Submitted {
                control: control.clone(),
            },
        ),
    ] {
        f.commit(vec![Change::NativeInput {
            run: f.target.run.clone(),
            event,
        }])?;
        if through == phase {
            break;
        }
    }
    Ok(())
}

fn payload(f: &Fixture, event: HookEvent) -> Result<HookPayload, Box<dyn std::error::Error>> {
    let run = f.run()?;
    Ok(HookPayload {
        session_id: run.session.native_session_id.ok_or("native UUID missing")?,
        cwd: run.location.directory,
        agent_id: None,
        event,
        activity: crate::manager_activity::StopActivityPayload::default(),
    })
}

fn prompt(f: &Fixture) -> Result<HookPayload, Box<dyn std::error::Error>> {
    payload(
        f,
        HookEvent::UserPromptSubmit {
            prompt: muxdock_core::vt::paste::normalize_text(&f.run()?.input, true),
        },
    )
}

fn post(
    hooks: &ClaudeHooks,
    body: &[u8],
    extra: &str,
    authorized: bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let settings: serde_json::Value = serde_json::from_str(hooks.settings())?;
    let hook = &settings["hooks"]["UserPromptSubmit"][0]["hooks"][0];
    let url = hook["url"].as_str().ok_or("URL missing")?;
    let address = url
        .strip_prefix("http://")
        .and_then(|s| s.strip_suffix("/hook"))
        .ok_or("invalid test URL")?;
    let auth = if authorized {
        hook["headers"]["Authorization"]
            .as_str()
            .ok_or("auth missing")?
    } else {
        "foreign"
    };
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    write!(
        stream,
        "POST /hook HTTP/1.1\r\nHost: {address}\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    // Allow server rejection before an unneeded body has been consumed.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    Ok(response)
}

fn send(hooks: &ClaudeHooks, payload: &HookPayload) -> TestResult {
    let response = post(hooks, &serde_json::to_vec(payload)?, "", true)?;
    assert!(response.starts_with("HTTP/1.1 200"), "callback not queued");
    Ok(())
}

#[test]
fn manager_claude_hooks_exact_prompt_stop_receipts_and_versioned_replay() -> TestResult {
    let (f, inbox, hooks, control) = setup("a\t青🙂\r\nb")?;
    stages(&f, &control, InputPhase::Submitted)?;
    hooks.arm(&control);
    send(&hooks, &prompt(&f)?)?;
    send(
        &hooks,
        &payload(
            &f,
            HookEvent::Stop {
                stop_hook_active: false,
            },
        )?,
    )?;
    assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 2);
    let run = f.run()?;
    let turn = run.claude_turn.ok_or("native observation missing")?;
    assert_eq!(turn.prompt, "a    青🙂\nb");
    assert_eq!(turn.stop_hook_active, Some(false));
    assert!(
        !run.started,
        "UserPromptSubmit can still be rejected by another hook"
    );
    assert!(run.stopped_evidence.is_none());
    assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 0);
    publish(&inbox, &f.receipt(1))?;
    publish(&inbox, &f.receipt(2))?;
    assert_eq!(inbox.collect(&f.store)?, 2);
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(
        saved.ledger().runs()[&f.target.run.run_id]
            .stopped_evidence
            .is_none()
    );
    let mut json = serde_json::to_value(saved.ledger())?;
    assert_eq!(json["version"], 4);
    let restored: muxdock_core::manager::ManagerLedger = serde_json::from_value(json.clone())?;
    assert_eq!(&restored, saved.ledger());
    for old in 1..=3 {
        json["version"] = old.into();
        assert!(
            serde_json::from_value::<muxdock_core::manager::ManagerLedger>(json.clone()).is_err()
        );
    }
    let last = saved
        .ledger()
        .history()
        .iter()
        .find(|d| matches!(d.changes.first(), Some(Change::ObserveClaudeTurn { .. })))
        .ok_or("hook history absent")?
        .clone();
    let receipt = f.store.transact(&f.target.manager_id, 0, last.clone())?;
    assert_eq!(receipt.source_event, last.source_event);
    assert_eq!(
        f.store.load(&f.target.manager_id)?.ledger().revision(),
        saved.ledger().revision()
    );
    assert!(
        f.commit(vec![Change::AcceptTask {
            task_id: TaskId("task".into()),
            run_id: f.target.run.run_id.clone(),
            task_revision: 1,
            evidence: "model claims Stop is enough".into(),
        }])
        .is_err()
    );
    Ok(())
}

#[test]
fn manager_claude_hooks_cannot_fill_pre_submit_consumption_or_uncertainty() -> TestResult {
    for phase in [
        InputPhase::Writing,
        InputPhase::Written,
        InputPhase::Consumed,
        InputPhase::Submitting,
        InputPhase::Uncertain,
    ] {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(
            &f,
            &control,
            if phase == InputPhase::Uncertain {
                InputPhase::Submitted
            } else {
                phase
            },
        )?;
        if phase == InputPhase::Uncertain {
            f.commit(vec![Change::NativeInput {
                run: f.target.run.clone(),
                event: NativeInputEvent::Uncertain {
                    reason: "completion write failed".into(),
                },
            }])?;
        }
        hooks.arm(&control);
        send(&hooks, &prompt(&f)?)?;
        assert!(hooks.collect(&f.store, &control, || Ok(())).is_err());
        assert!(f.run()?.claude_turn.is_none());
        assert_eq!(f.run()?.native_input.ok_or("input missing")?.phase, phase);
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_reject_unarmed_and_revoked_generations() -> TestResult {
    for arm_first in [false, true] {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        if arm_first {
            hooks.arm(&control);
        }
        send(&hooks, &prompt(&f)?)?;
        // Neither a later submission window nor a new human-return generation
        // can change the identity captured at callback ingress.
        let current = if arm_first {
            hooks.revoke();
            ControlStamp {
                generation: 3,
                ..control
            }
        } else {
            control
        };
        hooks.arm(&current);
        assert!(hooks.collect(&f.store, &current, || Ok(())).is_err());
        assert!(f.run()?.claude_turn.is_none());
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_reject_foreign_cwd_session_subagent_and_prompt() -> TestResult {
    for wrong in 0..6 {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        hooks.arm(&control);
        let mut event = prompt(&f)?;
        match wrong {
            0 => event.cwd = f.dir.path().to_string_lossy().into(),
            1 => event.cwd = ".".into(),
            2 => event.session_id = "different".into(),
            3 => event.agent_id = Some("subagent".into()),
            4 => {
                event.event = HookEvent::UserPromptSubmit {
                    prompt: "already_accepted fixture-task".into(),
                }
            }
            _ => {
                event.event = HookEvent::UserPromptSubmit {
                    prompt: "fixture-task ".into(),
                }
            }
        }
        send(&hooks, &event)?;
        assert!(
            hooks.collect(&f.store, &control, || Ok(())).is_err(),
            "accepted case {wrong}"
        );
        assert!(f.run()?.claude_turn.is_none());
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_reject_stop_without_prompt_and_duplicate_prompt() -> TestResult {
    for duplicate in [false, true] {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        hooks.arm(&control);
        if duplicate {
            send(&hooks, &prompt(&f)?)?;
            assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 1);
            send(&hooks, &prompt(&f)?)?;
        } else {
            send(
                &hooks,
                &payload(
                    &f,
                    HookEvent::Stop {
                        stop_hook_active: false,
                    },
                )?,
            )?;
        }
        assert!(hooks.collect(&f.store, &control, || Ok(())).is_err());
        assert!(f.run()?.stopped_evidence.is_none());
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_failed_binding_and_save_keep_callback_pending() -> TestResult {
    let (f, _, hooks, control) = setup("fixture-task")?;
    stages(&f, &control, InputPhase::Submitted)?;
    hooks.arm(&control);
    send(&hooks, &prompt(&f)?)?;
    assert!(
        hooks
            .collect(&f.store, &control, || Err(DispatchError::Blocked(
                "owned PID/cwd changed"
            )))
            .is_err()
    );
    let lock = f.store.locked(&f.target.manager_id)?;
    assert!(hooks.collect(&f.store, &control, || Ok(())).is_err());
    drop(lock);
    assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 1);
    assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 0);
    Ok(())
}

#[test]
fn manager_claude_hooks_original_run_survives_unlink_and_failure_keeps_receipts() -> TestResult {
    for valid in [false, true] {
        let (f, inbox, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        hooks.arm(&control);
        f.store.revise(
            &f.target.manager_id,
            1,
            &[WorkspaceChange::UnlinkProject {
                project_id: "project".into(),
            }],
            &f.catalog,
        )?;
        let event = if valid {
            prompt(&f)?
        } else {
            payload(
                &f,
                HookEvent::Stop {
                    stop_hook_active: true,
                },
            )?
        };
        send(&hooks, &event)?;
        assert_eq!(hooks.collect(&f.store, &control, || Ok(())).is_ok(), valid);
        publish(&inbox, &f.receipt(1))?;
        publish(&inbox, &f.receipt(2))?;
        assert_eq!(inbox.collect(&f.store)?, 2);
        assert!(f.run()?.report.is_some());
        assert!(f.run()?.stopped_evidence.is_none());
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_transport_rejects_auth_origin_partial_json_and_oversize() -> TestResult {
    for wrong in 0..5 {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        hooks.arm(&control);
        let body = match wrong {
            2 => b"{".to_vec(),
            3 => vec![b' '; crate::manager_receipts::MAX_RECEIPT_BYTES + 1],
            _ => serde_json::to_vec(&prompt(&f)?)?,
        };
        let extra = match wrong {
            1 => "Origin: http://foreign\r\n",
            4 => "Content-Length: 1\r\n",
            _ => "",
        };
        let response = post(&hooks, &body, extra, wrong != 0)?;
        assert!(!response.starts_with("HTTP/1.1 200"));
        let _ = hooks.collect(&f.store, &control, || Ok(()));
        assert!(f.run()?.claude_turn.is_none());
    }
    Ok(())
}

#[test]
fn manager_claude_hooks_queue_loss_never_becomes_complete_evidence() -> TestResult {
    let (f, _, hooks, control) = setup("fixture-task")?;
    stages(&f, &control, InputPhase::Submitted)?;
    hooks.arm(&control);
    for _ in 0..4 {
        send(&hooks, &prompt(&f)?)?;
    }
    let response = post(&hooks, &serde_json::to_vec(&prompt(&f)?)?, "", true)?;
    assert!(!response.starts_with("HTTP/1.1 200"));
    assert!(hooks.error().is_some());
    assert!(hooks.collect(&f.store, &control, || Ok(())).is_err());
    assert!(f.run()?.claude_turn.is_none());
    Ok(())
}

#[test]
fn manager_claude_observations_replay_rejects_foreign_control_and_run() -> TestResult {
    let (f, _, _, control) = setup("fixture-task")?;
    stages(&f, &control, InputPhase::Submitted)?;
    let change = |reference, stamp| Change::ObserveClaudeTurn {
        run: reference,
        event: ClaudeTurnEvent::PromptSubmitted {
            control: stamp,
            prompt: "fixture-task".into(),
        },
    };
    assert!(
        f.commit(vec![change(
            f.target.run.clone(),
            ControlStamp {
                generation: 2,
                ..control.clone()
            }
        )])
        .is_err()
    );
    let mut wrong = f.target.run.clone();
    wrong.launch_id = "foreign".into();
    assert!(f.commit(vec![change(wrong, control)]).is_err());
    assert!(f.run()?.claude_turn.is_none());
    Ok(())
}

#[test]
fn manager_claude_hook_source_collision_cannot_fake_a_committed_observation() -> TestResult {
    let (f, inbox, hooks, control) = setup("fixture-task")?;
    stages(&f, &control, InputPhase::Submitted)?;
    hooks.arm(&control);
    let event = prompt(&f)?;
    let saved = f.store.load(&f.target.manager_id)?;
    let source = EventId(format!(
        "claude-hook:{}:1",
        inbox
            .directory()
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("inbox name missing")?
    ));
    f.store.transact(
        &f.target.manager_id,
        saved.revision(),
        DecisionRequest {
            operation_id: OperationId(source.0.clone()),
            source_event: source,
            expected_revision: saved.ledger().revision(),
            rationale: serde_json::to_string(&event)?,
            changes: vec![Change::ReviseTask {
                id: TaskId("task".into()),
                spec: TaskSpec {
                    objective: "changed".into(),
                    scope: "fixture".into(),
                    acceptance: "fixture".into(),
                },
            }],
        },
    )?;
    send(&hooks, &event)?;
    assert!(hooks.collect(&f.store, &control, || Ok(())).is_err());
    assert!(f.run()?.claude_turn.is_none());
    Ok(())
}

#[test]
fn manager_activity_stop_registry_survives_collection_without_becoming_durable_or_stopped()
-> TestResult {
    use crate::manager_activity::{AllActivityState, RegistryObservation, StopAttribution};
    let (f, _, hooks, control) = setup("fixture-task")?;
    stages(&f, &control, InputPhase::Submitted)?;
    hooks.arm(&control);
    send(&hooks, &prompt(&f)?)?;
    let mut body = serde_json::to_value(payload(
        &f,
        HookEvent::Stop {
            stop_hook_active: false,
        },
    )?)?;
    body["background_tasks"] = serde_json::json!([{
        "id":"bg-1", "type":"shell", "status":"running", "command":"private-command"
    }]);
    body["session_crons"] = serde_json::json!([{
        "id":"wake-1", "schedule":"* * * * *", "recurring":true, "prompt":"private-wakeup"
    }]);
    assert!(post(&hooks, &serde_json::to_vec(&body)?, "", true)?.starts_with("HTTP/1.1 200"));
    let view = hooks.activity_stop(Some(&control), true, true);
    assert_eq!(view.attribution, StopAttribution::MatchesLiveBinding);
    assert!(
        matches!(view.background_tasks, RegistryObservation::Reported(ref tasks)
        if tasks.len() == 1 && tasks[0].id == "bg-1")
    );
    assert!(
        matches!(view.scheduled_wakes, RegistryObservation::Reported(ref wakes)
        if wakes.len() == 1 && wakes[0].id == "wake-1")
    );
    assert_eq!(view.all_activity, AllActivityState::Unverified);
    assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 2);
    assert_eq!(
        hooks
            .activity_stop(Some(&control), true, true)
            .callback_sequence,
        Some(2)
    );
    let saved = f.store.load(&f.target.manager_id)?;
    let json = serde_json::to_string(saved.ledger())?;
    assert!(!json.contains("background_tasks"));
    assert!(!json.contains("private-command"));
    assert!(!json.contains("private-wakeup"));
    assert!(f.run()?.stopped_evidence.is_none());
    assert!(f.run()?.native_input.is_some());
    assert_eq!(serde_json::to_value(saved.ledger())?["version"], 4);
    Ok(())
}

#[test]
fn manager_activity_empty_or_invalid_registry_never_blocks_independent_stop_collection()
-> TestResult {
    use crate::manager_activity::{AllActivityState, RegistryObservation};
    for invalid in [false, true] {
        let (f, _, hooks, control) = setup("fixture-task")?;
        stages(&f, &control, InputPhase::Submitted)?;
        hooks.arm(&control);
        send(&hooks, &prompt(&f)?)?;
        let mut body = serde_json::to_value(payload(
            &f,
            HookEvent::Stop {
                stop_hook_active: false,
            },
        )?)?;
        body["background_tasks"] = if invalid {
            serde_json::Value::Null
        } else {
            serde_json::json!([])
        };
        body["session_crons"] = serde_json::json!([]);
        assert!(post(&hooks, &serde_json::to_vec(&body)?, "", true)?.starts_with("HTTP/1.1 200"));
        assert_eq!(hooks.collect(&f.store, &control, || Ok(()))?, 2);
        let view = hooks.activity_stop(Some(&control), true, true);
        assert_eq!(
            view.background_tasks,
            if invalid {
                RegistryObservation::Rejected
            } else {
                RegistryObservation::Reported(vec![])
            }
        );
        assert_eq!(view.scheduled_wakes, RegistryObservation::Reported(vec![]));
        assert_eq!(view.all_activity, AllActivityState::Unverified);
        assert!(f.run()?.stopped_evidence.is_none());
    }
    Ok(())
}

#[test]
fn manager_activity_stop_snapshot_stays_stale_after_takeover_exit_or_observer_loss() -> TestResult {
    use crate::manager_activity::{AllActivityState, StopAttribution};
    let (f, _, hooks, control) = setup("fixture-task")?;
    hooks.arm(&control);
    send(
        &hooks,
        &payload(
            &f,
            HookEvent::Stop {
                stop_hook_active: true,
            },
        )?,
    )?;
    let changed = ControlStamp {
        generation: 2,
        ..control.clone()
    };
    let view = hooks.activity_stop(Some(&changed), true, true);
    assert_eq!(view.attribution, StopAttribution::ControllerChanged);
    assert_eq!(view.callback_control, Some(control.clone()));
    assert_eq!(view.stop_hook_active, Some(true));
    let exited = hooks.activity_stop(Some(&control), false, false);
    assert_eq!(exited.attribution, StopAttribution::BindingUnavailable);
    assert_eq!(exited.all_activity, AllActivityState::Unverified);
    for _ in 0..3 {
        send(&hooks, &prompt(&f)?)?;
    }
    let response = post(&hooks, &serde_json::to_vec(&prompt(&f)?)?, "", true)?;
    assert!(!response.starts_with("HTTP/1.1 200"));
    let lost = hooks.activity_stop(Some(&control), true, true);
    assert_eq!(lost.callback_sequence, Some(1));
    assert!(lost.observer_error.is_some());
    assert_eq!(lost.all_activity, AllActivityState::Unverified);
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_activity_unbound_or_foreign_stop_never_populates_original_run_registry() -> TestResult {
    use crate::manager_activity::{RegistryObservation, StopAttribution};
    for foreign in [false, true] {
        let (f, _, hooks, control) = setup("fixture-task")?;
        if foreign {
            hooks.arm(&control);
        }
        let mut body = serde_json::to_value(payload(
            &f,
            HookEvent::Stop {
                stop_hook_active: false,
            },
        )?)?;
        if foreign {
            body["session_id"] = "foreign".into();
        }
        body["background_tasks"] = serde_json::json!([]);
        assert!(post(&hooks, &serde_json::to_vec(&body)?, "", true)?.starts_with("HTTP/1.1 200"));
        let view = hooks.activity_stop(Some(&control), true, true);
        assert_eq!(
            view.attribution,
            if foreign {
                StopAttribution::IdentityMismatch
            } else {
                StopAttribution::NoSubmissionGeneration
            }
        );
        assert_eq!(view.background_tasks, RegistryObservation::NotReported);
        assert!(view.stop_hook_active.is_none());
    }
    Ok(())
}
