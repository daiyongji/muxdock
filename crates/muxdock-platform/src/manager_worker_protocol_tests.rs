use super::*;
use muxdock_core::manager::{RunId, TaskSpec};

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn sample() -> Result<(WorkerReceiptProtocol, TaskId, RunRef), Box<dyn std::error::Error>> {
    Ok((
        WorkerReceiptProtocol {
            version: 1,
            manager_id: ManagerId::new("manager-fixture".into())?,
            manager_record_path: "/registry/manager-fixture.json".into(),
            receipt_root: "/receipts".into(),
            receipt_leaf: format!("run-{}", "a".repeat(64)),
            task_spec: TaskSpec {
                objective: "original objective".into(),
                scope: "original scope".into(),
                acceptance: "actual checks".into(),
            },
            user_input: "  exact 青🙂\r\n\tbody\n".into(),
        },
        TaskId("task".into()),
        RunRef {
            run_id: RunId("run".into()),
            task_revision: 1,
            launch_id: "launch".into(),
        },
    ))
}

#[test]
fn manager_worker_protocol_preserves_task_and_input_and_invalid_unfilled_templates() -> TestResult {
    let (protocol, task_id, reference) = sample()?;
    let text = render(&protocol, &task_id, &reference)?;
    assert!(text.ends_with('\n'));
    let packet: WorkerPacket = serde_json::from_str(&text)?;
    assert_eq!(packet.task_input.as_bytes(), protocol.user_input.as_bytes());
    assert_eq!(packet.task, protocol.task_spec);
    assert_eq!(packet.started_template.manager_id, protocol.manager_id);
    assert_eq!(packet.started_template.task_id, task_id);
    assert_eq!(packet.started_template.run, reference);
    assert_eq!(packet.result_template.run, reference);
    assert!(
        matches!(packet.result_template.payload, ReceiptPayload::Result { ref report } if report.is_empty())
    );
    assert!(
        matches!(packet.question_template.payload, NativeMessagePayload::Question { ref body, .. } if body.is_empty())
    );
    assert!(
        packet
            .instructions
            .iter()
            .any(|text| text.contains("permission"))
    );
    assert!(
        !text.contains("manager-fixture.json"),
        "Worker does not need the private Manager record path"
    );
    Ok(())
}

#[test]
fn manager_worker_protocol_complete_packet_size_is_bounded_without_truncation() -> TestResult {
    let (mut protocol, task_id, reference) = sample()?;
    protocol.user_input = "x".repeat(MAX_NATIVE_INPUT_BYTES);
    assert!(render(&protocol, &task_id, &reference).is_err());
    protocol.user_input = "x".into();
    protocol.task_spec.scope = "x".repeat(MAX_NATIVE_INPUT_BYTES);
    assert!(render(&protocol, &task_id, &reference).is_err());
    Ok(())
}

#[test]
fn manager_worker_protocol_v1_wire_is_frozen_for_saved_run_revalidation() -> TestResult {
    let (protocol, task, reference) = sample()?;
    let directory = launch_path(&Path::new(&protocol.receipt_root).join(&protocol.receipt_leaf));
    let expected = include_str!("../tests/fixtures/manager_worker_input_v1.json").replace(
        "\"__NATIVE_DIRECTORY__\"",
        &serde_json::to_string(directory.to_str().ok_or("path")?)?,
    );
    assert_eq!(render(&protocol, &task, &reference)?, expected);
    Ok(())
}
