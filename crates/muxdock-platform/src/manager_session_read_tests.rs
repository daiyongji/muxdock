use super::*;
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_store::write_document;
use muxdock_core::manager_session::{ManagerSessionId, ManagerSessionLaunch, ManagerSessionRef};
use serde_json::json;

#[test]
fn manager_session_read_keeps_exit_claim_and_original_agent_without_live_probe_or_write()
-> TestResult {
    let f = Fixture::new()?;
    let mut saved = f.store.load(&f.id)?;
    let directory = VerifiedLocalDirectory::capture(&saved.settings().workspace)?;
    let reference = ManagerSessionRef {
        session_id: ManagerSessionId("saved-independent-manager".into()),
        launch_id: "manager-reader-launch".into(),
        native_session_id: "12345678-1234-4234-8234-123456789abc".into(),
        control_generation: 0,
    };
    let worker_runs = saved.ledger().runs().clone();
    let config_revision = saved.revision();
    let workspace = saved.settings().workspace.clone();
    saved.transact(
        config_revision,
        DecisionRequest {
            source_event: EventId("synthetic-manager-observation".into()),
            operation_id: OperationId("synthetic-manager-observation".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "PRIVATE_ACTOR_SOURCE_NOT_A_PERMIT".into(),
            changes: vec![
                Change::BeginManagerSession {
                    launch: ManagerSessionLaunch {
                        session: reference.clone(),
                        agent: Agent::ClaudeCode,
                        workspace,
                        directory: directory.identity().clone(),
                    },
                },
                Change::RecordManagerSessionChild {
                    session: reference.clone(),
                    pid: 42,
                },
                Change::ObserveManagerSessionBinding {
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
    assert_eq!(saved.revision(), config_revision);
    assert_eq!(saved.ledger().runs(), &worker_runs);
    write_document(&f.path(), &saved, false)?;
    let catalog = parse_catalog("version=2\n")?;
    f.store.revise(
        &f.id,
        config_revision,
        &[WorkspaceChange::UpdateProfile {
            name: "preferred tool changed".into(),
            agent: Agent::Codex,
        }],
        &catalog,
    )?;
    let bytes = fs::read(f.path())?;
    let held = f.store.locked(&f.id)?;
    let view = f.reader().read(ReadQuery::Overview {})?;
    assert!(view.snapshot_only);
    assert_eq!(view.data["agent"], "Codex");
    let actor = &view.data["native_manager_session"];
    assert_eq!(actor["session_id"], json!(reference.session_id));
    assert_eq!(actor["agent"], "ClaudeCode");
    assert_eq!(actor["child_pid"], 42);
    assert_eq!(actor["binding_observed"], true);
    assert_eq!(actor["child_exit_observed"], true);
    assert_eq!(actor["directory_reserved"], true);
    assert!(actor.get("alive").is_none());
    assert!(actor.get("stopped_evidence").is_none());
    assert_eq!(view.data["local_native_launch_attempts"], 1);
    assert!(!serde_json::to_string(&view)?.contains("PRIVATE_ACTOR_SOURCE"));
    assert_eq!(fs::read(f.path())?, bytes);
    drop(held);
    Ok(())
}
