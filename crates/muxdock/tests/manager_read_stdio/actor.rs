//! v11 recovery through the real stdio binary, using synthetic saved facts only.
use super::*;
use muxdock_core::manager_session::{ManagerSessionId, ManagerSessionLaunch, ManagerSessionRef};
use muxdock_platform::manager_local_directory::VerifiedLocalDirectory;

#[test]
fn manager_session_stdio_reads_v11_snapshot_but_cannot_record_native_observations() -> TestResult {
    let fixture = Fixture::new()?;
    let mut saved = fixture.store.load(&fixture.id)?;
    let reference = ManagerSessionRef {
        session_id: ManagerSessionId("stdio-manager-session".into()),
        launch_id: "stdio-manager-launch".into(),
        native_session_id: "12345678-1234-4234-8234-123456789abc".into(),
        control_generation: 0,
    };
    let directory = VerifiedLocalDirectory::capture(&saved.settings().workspace)?;
    let workspace = saved.settings().workspace.clone();
    let launch = ManagerSessionLaunch {
        session: reference.clone(),
        agent: Agent::ClaudeCode,
        workspace,
        directory: directory.identity().clone(),
    };
    saved.transact(
        saved.revision(),
        DecisionRequest {
            source_event: EventId("actor-stdio-fixture".into()),
            operation_id: OperationId("actor-stdio-fixture".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "synthetic lifecycle; not native evidence".into(),
            changes: vec![
                Change::BeginManagerSession {
                    launch: launch.clone(),
                },
                Change::RecordManagerSessionChild {
                    session: reference.clone(),
                    pid: 42,
                },
                Change::ObserveManagerSessionExit {
                    session: reference.clone(),
                    pid: 42,
                },
            ],
        },
    )?;
    let path = fixture
        .store
        .root()
        .join(format!("{}.json", fixture.id.as_str()));
    fs::write(&path, serde_json::to_vec_pretty(&saved)?)?;
    let before = registry_snapshot(fixture.store.root())?;
    let common = json!({
        "expected_configuration_revision":saved.revision(),
        "expected_ledger_revision":saved.ledger().revision()
    });
    let mut plan = common.clone();
    plan["planning_id"] = json!("cannot-start-an-actor");
    plan["operations"] = json!([{"kind":"begin_manager_session","launch":launch}]);
    let mut request = common;
    request["request_id"] = json!("cannot-observe-an-actor");
    request["message"] =
        json!({"kind":"observe_manager_session_exit","session":reference,"pid":42});
    let responses = exchange(
        &fixture,
        PLANNING_MODE,
        vec![
            call(2, "manager_read", json!({"view":"overview"})),
            call(3, "manager_plan", plan),
            call(4, "manager_request", request),
        ],
    )?;
    let view = tool_data(&responses[1])?;
    assert_eq!(view["snapshot_only"], true);
    assert_eq!(
        view["data"]["native_manager_session"]["child_exit_observed"],
        true
    );
    assert_eq!(
        view["data"]["native_manager_session"]["directory_reserved"],
        true
    );
    assert!(
        view["data"]["native_manager_session"]
            .get("alive")
            .is_none()
    );
    assert_eq!(responses[2]["error"]["code"], -32602);
    assert_eq!(responses[3]["error"]["code"], -32602);
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}
