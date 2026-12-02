#![allow(clippy::unwrap_used)]

use super::*;
use crate::execution::{
    AGENT_BRIDGE_PROTOCOL_VERSION, CapabilityAdvertisementV1, CapabilityCallArgsV1,
    CapabilityCallV1, CapabilityEventV1, ExecuteRequestV1, ExecutionCapabilityKindV1,
    ExecutionCapabilityV1, ExecutionEventV1, ExecutionOperationV1, ExecutionResultV1,
    ExecutionTerminationV1,
};
use crate::ids::ClientId;

fn advertisement() -> CapabilityAdvertisementV1 {
    CapabilityAdvertisementV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        generation: 1,
        capabilities: vec![ExecutionCapabilityV1 {
            capability_id: "workspace-1".into(),
            kind: ExecutionCapabilityKindV1::LocalWorkspace,
            label: "test workspace".into(),
            operations: vec![
                ExecutionOperationV1::Execute,
                ExecutionOperationV1::ReadFile,
                ExecutionOperationV1::WriteFile,
            ],
            max_timeout_ms: 30_000,
        }],
    }
}

fn request(id: &str) -> ExecuteRequestV1 {
    ExecuteRequestV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: id.into(),
        run_id: "run-1".into(),
        capability_id: "workspace-1".into(),
        cwd_relative: String::new(),
        argv: vec!["printf".into(), "ok".into()],
        timeout_ms: 1_000,
    }
}

#[test]
fn host_session_admits_generic_file_calls_with_same_correlation_bounds() {
    let executor = ClientId::from_bytes([9; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    let call = CapabilityCallV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: "read-1".into(),
        run_id: "run-1".into(),
        capability_id: "workspace-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        args: CapabilityCallArgsV1::ReadFile {
            path_relative: "notes.txt".into(),
            max_bytes: 1024,
        },
        timeout_ms: 1_000,
    };
    assert_eq!(host.begin_call(&call), Ok(()));
    assert_eq!(
        host.begin_call(&call),
        Err(BridgeStateError::DuplicateRequest)
    );
    assert_eq!(
        host.receive(executor, &started("read-1")),
        Err(BridgeStateError::InvalidPayload)
    );
    let started_event = CapabilityEventV1::Started {
        request_id: "read-1".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::ReadFile,
    };
    assert_eq!(host.receive_call(executor, &started_event), Ok(None));
    assert_eq!(
        host.receive_call(executor, &started_event),
        Err(BridgeStateError::InvalidOrder)
    );
    let finished_event = CapabilityEventV1::Finished {
        request_id: "read-1".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        result: Box::new(crate::execution::CapabilityResultV1::ReadFile {
            bytes: b"notes".to_vec(),
            eof: true,
        }),
    };
    assert_eq!(
        host.receive_call(executor, &finished_event),
        Ok(Some(finished_event))
    );
}

#[test]
fn host_file_call_enforces_original_read_limit_and_write_length() {
    let executor = ClientId::from_bytes([8; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    let read = CapabilityCallV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: "read-limit".into(),
        run_id: "run-1".into(),
        capability_id: "workspace-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        args: CapabilityCallArgsV1::ReadFile {
            path_relative: "notes.txt".into(),
            max_bytes: 3,
        },
        timeout_ms: 1_000,
    };
    host.begin_call(&read).unwrap();
    host.receive_call(
        executor,
        &CapabilityEventV1::Started {
            request_id: "read-limit".into(),
            run_id: "run-1".into(),
            operation: ExecutionOperationV1::ReadFile,
        },
    )
    .unwrap();
    assert_eq!(
        host.receive_call(
            executor,
            &CapabilityEventV1::Finished {
                request_id: "read-limit".into(),
                run_id: "run-1".into(),
                operation: ExecutionOperationV1::ReadFile,
                result: Box::new(crate::execution::CapabilityResultV1::ReadFile {
                    bytes: b"four".to_vec(),
                    eof: false,
                }),
            },
        ),
        Err(BridgeStateError::OutputLimit)
    );
    let read_completed = CapabilityEventV1::Finished {
        request_id: "read-limit".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        result: Box::new(crate::execution::CapabilityResultV1::ReadFile {
            bytes: b"ok".to_vec(),
            eof: true,
        }),
    };
    assert_eq!(
        host.receive_call(executor, &read_completed),
        Ok(Some(read_completed))
    );

    let write = CapabilityCallV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: "write-length".into(),
        run_id: "run-1".into(),
        capability_id: "workspace-1".into(),
        operation: ExecutionOperationV1::WriteFile,
        args: CapabilityCallArgsV1::WriteFile {
            path_relative: "notes.txt".into(),
            bytes: b"abc".to_vec(),
            overwrite: true,
        },
        timeout_ms: 1_000,
    };
    host.begin_call(&write).unwrap();
    host.receive_call(
        executor,
        &CapabilityEventV1::Started {
            request_id: "write-length".into(),
            run_id: "run-1".into(),
            operation: ExecutionOperationV1::WriteFile,
        },
    )
    .unwrap();
    assert_eq!(
        host.receive_call(
            executor,
            &CapabilityEventV1::Finished {
                request_id: "write-length".into(),
                run_id: "run-1".into(),
                operation: ExecutionOperationV1::WriteFile,
                result: Box::new(crate::execution::CapabilityResultV1::WriteFile {
                    bytes_written: 2,
                }),
            },
        ),
        Err(BridgeStateError::OutputMismatch)
    );
    let completed = CapabilityEventV1::Finished {
        request_id: "write-length".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::WriteFile,
        result: Box::new(crate::execution::CapabilityResultV1::WriteFile { bytes_written: 3 }),
    };
    assert_eq!(host.receive_call(executor, &completed), Ok(Some(completed)));
}

#[test]
fn host_correlates_ordered_events_into_one_tool_reply() {
    let executor = ClientId::from_bytes([1; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    host.begin(&request("req-1")).unwrap();
    host.receive(
        executor,
        &ExecutionEventV1::Started {
            request_id: "req-1".into(),
            run_id: "run-1".into(),
        },
    )
    .unwrap();
    let reply = host
        .receive(
            executor,
            &ExecutionEventV1::Finished {
                request_id: "req-1".into(),
                run_id: "run-1".into(),
                result: Box::new(ExecutionResultV1 {
                    termination: ExecutionTerminationV1 {
                        exit_code: Some(0),
                        signal: None,
                    },
                    stdout: b"ok".to_vec(),
                    stderr: Vec::new(),
                    output_truncated: false,
                    duration_ms: 1,
                }),
            },
        )
        .unwrap()
        .unwrap();
    assert!(matches!(reply.outcome, ToolOutcome::Finished(_)));
}

#[test]
fn executor_gate_deduplicates_same_request_and_replays_completion() {
    let mut gate = ExecutorGate::new(advertisement()).unwrap();
    assert_eq!(gate.admit(&request("req-1")).unwrap(), Admission::Execute);
    assert_eq!(
        gate.admit(&request("req-1")).unwrap(),
        Admission::AlreadyAccepted
    );
    let event = ExecutionEventV1::Finished {
        request_id: "req-1".into(),
        run_id: "run-1".into(),
        result: Box::new(ExecutionResultV1 {
            termination: ExecutionTerminationV1 {
                exit_code: Some(0),
                signal: None,
            },
            stdout: b"ok".to_vec(),
            stderr: Vec::new(),
            output_truncated: false,
            duration_ms: 1,
        }),
    };
    gate.complete(event.clone()).unwrap();
    assert!(
        matches!(gate.admit(&request("req-1")).unwrap(), Admission::Replay(replayed) if *replayed == event)
    );
}

#[test]
fn executor_gate_replays_typed_completion_without_cross_operation_overwrite() {
    let mut gate = ExecutorGate::new(advertisement()).unwrap();
    let call = CapabilityCallV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: "typed-1".into(),
        run_id: "run-1".into(),
        capability_id: "workspace-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        args: CapabilityCallArgsV1::ReadFile {
            path_relative: "notes.txt".into(),
            max_bytes: 10,
        },
        timeout_ms: 1_000,
    };
    assert_eq!(gate.admit_call(&call), Ok(Admission::Execute));
    let wrong_operation = CapabilityEventV1::Finished {
        request_id: "typed-1".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::WriteFile,
        result: Box::new(crate::execution::CapabilityResultV1::WriteFile { bytes_written: 1 }),
    };
    assert_eq!(
        gate.complete_call(wrong_operation),
        Err(BridgeStateError::WrongRequest)
    );
    let completion = CapabilityEventV1::Finished {
        request_id: "typed-1".into(),
        run_id: "run-1".into(),
        operation: ExecutionOperationV1::ReadFile,
        result: Box::new(crate::execution::CapabilityResultV1::ReadFile {
            bytes: b"ok".to_vec(),
            eof: true,
        }),
    };
    gate.complete_call(completion.clone()).unwrap();
    assert!(matches!(
        gate.admit_call(&call),
        Ok(Admission::CapabilityReplay(replayed)) if *replayed == completion
    ));
}

#[test]
fn disconnect_returns_unknown_without_retry_permission() {
    let executor = ClientId::from_bytes([2; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    host.begin(&request("req-1")).unwrap();
    let reply = host.disconnect().unwrap();
    assert_eq!(reply.outcome, ToolOutcome::Unknown);
    assert!(matches!(
        host.begin(&request("req-2")),
        Err(BridgeStateError::Closed)
    ));
}

fn started(id: &str) -> ExecutionEventV1 {
    ExecutionEventV1::Started {
        request_id: id.into(),
        run_id: "run-1".into(),
    }
}

fn output(id: &str, sequence: u64, bytes: Vec<u8>) -> ExecutionEventV1 {
    ExecutionEventV1::Output {
        request_id: id.into(),
        run_id: "run-1".into(),
        sequence,
        stream: ExecutionOutputStreamV1::Stdout,
        bytes,
    }
}

fn finished(id: &str, bytes: Vec<u8>) -> ExecutionEventV1 {
    ExecutionEventV1::Finished {
        request_id: id.into(),
        run_id: "run-1".into(),
        result: Box::new(ExecutionResultV1 {
            termination: ExecutionTerminationV1 {
                exit_code: Some(0),
                signal: None,
            },
            stdout: bytes,
            stderr: Vec::new(),
            output_truncated: false,
            duration_ms: 1,
        }),
    }
}

#[test]
fn foreign_executor_run_and_request_cannot_finish_pending_call() {
    let executor = ClientId::from_bytes([3; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    host.begin(&request("req-1")).unwrap();
    assert_eq!(
        host.receive(ClientId::from_bytes([4; 16]), &started("req-1")),
        Err(BridgeStateError::WrongExecutor)
    );
    assert_eq!(
        host.receive(executor, &started("req-other")),
        Err(BridgeStateError::WrongRequest)
    );
    assert_eq!(
        host.receive(
            executor,
            &ExecutionEventV1::Started {
                request_id: "req-1".into(),
                run_id: "different-run".into(),
            }
        ),
        Err(BridgeStateError::WrongRequest)
    );
    host.receive(executor, &started("req-1")).unwrap();
    let reply = host
        .receive(executor, &finished("req-1", b"ok".to_vec()))
        .unwrap()
        .unwrap();
    assert_eq!(reply.run_id, "run-1");
    assert_eq!(reply.request_id, "req-1");
    assert_eq!(
        host.receive(executor, &finished("req-1", b"ok".to_vec())),
        Err(BridgeStateError::WrongRequest)
    );
    assert_eq!(
        host.begin(&request("req-1")),
        Err(BridgeStateError::DuplicateRequest)
    );
}

#[test]
fn sequence_errors_and_contradictory_results_do_not_advance_host() {
    let executor = ClientId::from_bytes([3; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    host.begin(&request("req-1")).unwrap();
    assert_eq!(
        host.receive(executor, &output("req-1", 1, b"a".to_vec())),
        Err(BridgeStateError::InvalidOrder)
    );
    assert_eq!(
        host.receive(executor, &finished("req-1", b"a".to_vec())),
        Err(BridgeStateError::InvalidOrder)
    );
    host.receive(executor, &started("req-1")).unwrap();
    assert_eq!(
        host.receive(executor, &output("req-1", 2, b"a".to_vec())),
        Err(BridgeStateError::InvalidOrder)
    );
    host.receive(executor, &output("req-1", 1, b"a".to_vec()))
        .unwrap();
    assert_eq!(
        host.receive(executor, &output("req-1", 1, b"a".to_vec())),
        Err(BridgeStateError::InvalidOrder)
    );
    assert_eq!(
        host.receive(executor, &finished("req-1", b"b".to_vec())),
        Err(BridgeStateError::OutputMismatch)
    );
    assert!(
        host.receive(executor, &finished("req-1", b"a".to_vec()))
            .unwrap()
            .is_some()
    );
}

#[test]
fn streaming_output_is_bounded_across_chunks_and_disconnect_is_once() {
    let executor = ClientId::from_bytes([3; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    host.begin(&request("req-1")).unwrap();
    host.receive(executor, &started("req-1")).unwrap();
    for sequence in 1..=2 {
        host.receive(
            executor,
            &output("req-1", sequence, vec![0xFF; RESULT_OUTPUT_MAX_BYTES / 2]),
        )
        .unwrap();
    }
    assert_eq!(
        host.receive(executor, &output("req-1", 3, vec![0xFF])),
        Err(BridgeStateError::OutputLimit)
    );
    assert_eq!(host.disconnect().unwrap().outcome, ToolOutcome::Unknown);
    assert!(host.disconnect().is_none());
    assert_eq!(
        host.receive(executor, &finished("req-1", Vec::new())),
        Err(BridgeStateError::Closed)
    );
}

#[test]
fn admission_refuses_denied_targets_timeouts_changed_ids_and_completion_overwrite() {
    let mut gate = ExecutorGate::new(advertisement()).unwrap();
    let mut denied = request("req-1");
    denied.capability_id = "foreign-workspace".into();
    assert_eq!(gate.admit(&denied), Err(BridgeStateError::CapabilityDenied));
    denied = request("req-1");
    denied.timeout_ms = 30_001;
    assert_eq!(gate.admit(&denied), Err(BridgeStateError::CapabilityDenied));
    assert_eq!(gate.admit(&request("req-1")), Ok(Admission::Execute));
    let mut changed = request("req-1");
    changed.argv.push("changed".into());
    assert_eq!(gate.admit(&changed), Err(BridgeStateError::RequestConflict));
    assert_eq!(
        gate.complete(started("req-1")),
        Err(BridgeStateError::InvalidOrder)
    );
    assert_eq!(
        gate.complete(finished("unknown", Vec::new())),
        Err(BridgeStateError::WrongRequest)
    );
    gate.complete(finished("req-1", b"original".to_vec()))
        .unwrap();
    assert_eq!(
        gate.complete(finished("req-1", b"different".to_vec())),
        Err(BridgeStateError::RequestConflict)
    );
    assert_eq!(
        gate.admit(&request("req-1")),
        Ok(Admission::Replay(Box::new(finished(
            "req-1",
            b"original".to_vec()
        ))))
    );
    gate.disconnect();
    assert_eq!(gate.admit(&request("req-2")), Err(BridgeStateError::Closed));
}

#[test]
fn request_history_is_bounded_without_evicting_replay_tombstones() {
    let mut gate = ExecutorGate::new(advertisement()).unwrap();
    let executor = ClientId::from_bytes([3; 16]);
    let mut host = HostSession::new(executor, advertisement()).unwrap();
    for index in 0..REQUESTS_PER_ROOM {
        let id = format!("req-{index}");
        let req = request(&id);
        assert_eq!(gate.admit(&req), Ok(Admission::Execute));
        host.begin(&req).unwrap();
        host.receive(executor, &started(&id)).unwrap();
        let completion = finished(&id, Vec::new());
        gate.complete(completion.clone()).unwrap();
        host.receive(executor, &completion).unwrap();
    }
    assert_eq!(
        gate.admit(&request("overflow")),
        Err(BridgeStateError::Capacity)
    );
    assert_eq!(
        host.begin(&request("overflow")),
        Err(BridgeStateError::Capacity)
    );
    assert!(matches!(
        gate.admit(&request("req-0")),
        Ok(Admission::Replay(_))
    ));
    assert_eq!(
        host.begin(&request("req-0")),
        Err(BridgeStateError::DuplicateRequest)
    );
}
