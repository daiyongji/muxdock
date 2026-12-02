use super::*;
use crate::manager::{EventId, GoalId, OperationId};
use crate::project_catalog::parse_catalog;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn catalog() -> Result<ProjectCatalog, crate::project_catalog::CatalogError> {
    parse_catalog(
        "version=2\n[[project]]\nid='alpha'\nname='Alpha'\npath='/source-alpha'\ntarget='local'\n[[project]]\nid='beta'\nname='Beta'\npath='/source-beta'\ntarget='local'\n",
    )
}
fn receipt() -> CreationReceipt {
    CreationReceipt {
        request_id: "manager-create-host-001".into(),
        request: CreationRequestSummary {
            settings: CreationSettings {
                name: "原始 Manager".into(),
                workspace: std::env::temp_dir().join("chosen-alias"),
                agent: Agent::ClaudeCode,
            },
            initial_projects: vec![
                CreationProject {
                    project_id: "beta".into(),
                    agent: Some(Agent::Codex),
                },
                CreationProject {
                    project_id: "alpha".into(),
                    agent: None,
                },
            ],
        },
        resolved_workspace: std::env::temp_dir().join("resolved-manager"),
        catalog: Some(CreationCatalogSource {
            path: std::env::temp_dir().join("explicit-projects.toml"),
            fingerprint: "ab".repeat(32),
        }),
        initial_configuration_revision: 0,
    }
}
fn fixture() -> Result<ManagerWorkspace, Box<dyn std::error::Error>> {
    Ok(ManagerWorkspace::new_with_creation(
        ManagerId::new("manager-created".into())?,
        receipt(),
        Some(&catalog()?),
    )?)
}
fn decision() -> DecisionRequest {
    DecisionRequest {
        source_event: EventId("saved-goal".into()),
        operation_id: OperationId("saved-goal-operation".into()),
        expected_revision: 0,
        rationale: "only saved management facts".into(),
        changes: vec![Change::CreateGoal {
            id: GoalId("goal".into()),
            objective: "stored objective".into(),
            acceptance: "stored checks".into(),
        }],
    }
}
fn replace(value: &mut Value, pointer: &str, replacement: Value) -> TestResult {
    *value.pointer_mut(pointer).ok_or("missing fixture field")? = replacement;
    Ok(())
}
fn rejects(value: Value) {
    assert!(serde_json::from_value::<ManagerWorkspace>(value).is_err());
}

#[test]
fn manager_workspace_creation_is_one_initial_configuration_and_unchanged_ledger_format()
-> TestResult {
    let manager = fixture()?;
    let original = receipt();
    assert_eq!(manager.creation_receipt(), Some(&original));
    assert_eq!(manager.revision(), 0);
    assert_eq!(manager.settings().workspace, original.resolved_workspace);
    assert_ne!(
        manager.settings().workspace,
        original.request.settings.workspace
    );
    assert_eq!(manager.projects().len(), 2);
    assert_eq!(manager.projects()["alpha"].agent, None);
    assert_eq!(manager.projects()["beta"].agent, Some(Agent::Codex));
    assert_eq!(manager.ledger().revision(), 0);
    let wire = serde_json::to_value(&manager)?;
    assert_eq!(wire["version"], 3);
    assert_eq!(wire["ledger"]["version"], 1);
    assert_eq!(serde_json::from_value::<ManagerWorkspace>(wire)?, manager);
    Ok(())
}

#[test]
fn manager_workspace_creation_empty_members_need_no_catalog_or_external_facts() -> TestResult {
    let mut original = receipt();
    original.request.initial_projects.clear();
    original.catalog = None;
    let manager = ManagerWorkspace::new_with_creation(
        ManagerId::new("manager-empty".into())?,
        original.clone(),
        None,
    )?;
    assert!(manager.projects().is_empty());
    assert!(manager.ledger().runs().is_empty());
    assert!(manager.ledger().messages().messages().is_empty());
    assert_eq!(manager.creation_receipt(), Some(&original));
    assert_eq!(
        serde_json::from_str::<ManagerWorkspace>(&serde_json::to_string(&manager)?)?,
        manager
    );
    Ok(())
}

#[test]
fn manager_workspace_creation_v3_missing_null_downgraded_and_future_fields_reject() -> TestResult {
    let wire = serde_json::to_value(fixture()?)?;
    let mut missing = wire.clone();
    missing
        .as_object_mut()
        .ok_or("workspace object")?
        .remove("creation_receipt");
    rejects(missing);
    for version in [1, 2, 4, 99] {
        let mut changed = wire.clone();
        changed["version"] = version.into();
        rejects(changed);
    }
    for pointer in [
        "/creation_receipt",
        "/native_launch_budget",
        "/creation_receipt/request",
        "/creation_receipt/request/settings",
        "/creation_receipt/request/initial_projects",
        "/creation_receipt/resolved_workspace",
        "/creation_receipt/catalog",
    ] {
        let mut changed = wire.clone();
        replace(&mut changed, pointer, Value::Null)?;
        rejects(changed);
    }
    let mut missing_budget = wire;
    missing_budget
        .as_object_mut()
        .ok_or("workspace object")?
        .remove("native_launch_budget");
    rejects(missing_budget);
    Ok(())
}

#[test]
fn manager_workspace_creation_every_new_nested_shape_rejects_unknown_semantics() -> TestResult {
    let wire = serde_json::to_value(fixture()?)?;
    for pointer in [
        "",
        "/creation_receipt",
        "/creation_receipt/request",
        "/creation_receipt/request/settings",
        "/creation_receipt/request/initial_projects/0",
        "/creation_receipt/catalog",
    ] {
        let mut changed = wire.clone();
        changed
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .ok_or("missing fixture object")?
            .insert("native_evidence".into(), "not authority".into());
        rejects(changed);
    }
    Ok(())
}

#[test]
fn manager_workspace_creation_old_versions_remain_readable_without_synthetic_receipts() -> TestResult
{
    let old = ManagerWorkspace::new(
        ManagerId::new("manager-old".into())?,
        ManagerSettings {
            name: "old".into(),
            workspace: std::env::temp_dir().join("old-manager"),
            agent: Agent::Codex,
        },
    )?;
    let v2 = serde_json::to_value(&old)?;
    assert_eq!(v2["version"], 2);
    assert!(v2.get("creation_receipt").is_none());
    let mut v1 = v2.clone();
    v1["version"] = 1.into();
    v1.as_object_mut()
        .ok_or("workspace object")?
        .remove("native_launch_budget");
    for wire in [v1, v2] {
        let loaded: ManagerWorkspace = serde_json::from_value(wire.clone())?;
        assert_eq!(serde_json::to_value(&loaded)?, wire);
        assert!(loaded.creation_receipt().is_none());
        for field in [Value::Null, serde_json::to_value(receipt())?] {
            let mut forged = wire.clone();
            forged["creation_receipt"] = field;
            rejects(forged);
        }
        let mut changed = loaded;
        changed.transact(0, decision())?;
        assert_eq!(serde_json::to_value(&changed)?["version"], 2);
        assert!(changed.creation_receipt().is_none());
    }
    Ok(())
}

#[test]
fn manager_workspace_creation_receipt_survives_profile_members_budget_and_ledger_changes()
-> TestResult {
    let mut manager = fixture()?;
    let original = manager.creation_receipt().cloned();
    manager.revise(
        0,
        &[
            WorkspaceChange::UpdateProfile {
                name: "renamed".into(),
                agent: Agent::Codex,
            },
            WorkspaceChange::UnlinkProject {
                project_id: "alpha".into(),
            },
            WorkspaceChange::SetNativeLaunchBudget {
                budget: NativeLaunchBudget::Limited(0),
            },
        ],
        &catalog()?,
    )?;
    assert_eq!(manager.revision(), 1);
    assert_eq!(manager.creation_receipt(), original.as_ref());
    manager.transact(1, decision())?;
    let wire = serde_json::to_value(&manager)?;
    assert_eq!(wire["version"], 3);
    assert_eq!(wire["creation_receipt"], serde_json::to_value(original)?);
    assert_eq!(serde_json::from_value::<ManagerWorkspace>(wire)?, manager);
    Ok(())
}

#[test]
fn manager_workspace_creation_initial_revision_profile_members_and_directory_must_agree()
-> TestResult {
    let wire = serde_json::to_value(fixture()?)?;
    for (pointer, value) in [
        ("/creation_receipt/initial_configuration_revision", json!(1)),
        ("/settings/name", json!("unrecorded change")),
        ("/settings/agent", json!("Codex")),
        ("/projects", json!({})),
        ("/native_launch_budget", json!({"limited": 1})),
        (
            "/settings/workspace",
            serde_json::to_value(std::env::temp_dir().join("different-directory"))?,
        ),
    ] {
        let mut changed = wire.clone();
        replace(&mut changed, pointer, value)?;
        rejects(changed);
    }
    let mut changed = wire;
    changed["revision"] = 1.into();
    changed["settings"]["workspace"] =
        serde_json::to_value(std::env::temp_dir().join("still-immutable"))?;
    rejects(changed);
    Ok(())
}

#[test]
fn manager_workspace_creation_constructor_requires_matching_v2_catalog_and_known_members()
-> TestResult {
    let id = ManagerId::new("manager-invalid".into())?;
    assert!(ManagerWorkspace::new_with_creation(id.clone(), receipt(), None).is_err());
    let mut legacy = catalog()?;
    legacy.source = CatalogSource::V1Projected;
    assert!(ManagerWorkspace::new_with_creation(id.clone(), receipt(), Some(&legacy)).is_err());
    let mut missing = receipt();
    missing.request.initial_projects[0].project_id = "removed".into();
    assert!(ManagerWorkspace::new_with_creation(id.clone(), missing, Some(&catalog()?)).is_err());
    let mut duplicate = receipt();
    duplicate
        .request
        .initial_projects
        .push(duplicate.request.initial_projects[0].clone());
    assert!(ManagerWorkspace::new_with_creation(id.clone(), duplicate, Some(&catalog()?)).is_err());
    let mut no_source = receipt();
    no_source.catalog = None;
    assert!(ManagerWorkspace::new_with_creation(id, no_source, Some(&catalog()?)).is_err());
    Ok(())
}

#[test]
fn manager_workspace_creation_receipt_rejects_bad_identity_paths_and_fingerprints() -> TestResult {
    let wire = serde_json::to_value(fixture()?)?;
    for (pointer, value) in [
        ("/creation_receipt/request_id", json!("")),
        ("/creation_receipt/request_id", json!("../path")),
        ("/creation_receipt/request_id", json!("x".repeat(129))),
        ("/creation_receipt/catalog/fingerprint", json!("ab")),
        (
            "/creation_receipt/catalog/fingerprint",
            json!("AB".repeat(32)),
        ),
        ("/creation_receipt/catalog/path", json!("relative.toml")),
        ("/creation_receipt/resolved_workspace", json!("relative")),
        (
            "/creation_receipt/request/settings/workspace",
            json!("relative"),
        ),
    ] {
        let mut changed = wire.clone();
        replace(&mut changed, pointer, value)?;
        rejects(changed);
    }
    Ok(())
}

#[test]
fn manager_workspace_creation_summary_retains_original_order_and_alias_for_retry_comparison()
-> TestResult {
    let manager = fixture()?;
    let original = manager
        .creation_receipt()
        .ok_or("missing creation receipt")?;
    assert_eq!(original.request.initial_projects[0].project_id, "beta");
    let mut reordered = original.request.clone();
    reordered.initial_projects.reverse();
    assert_ne!(original.request, reordered);
    let mut resolved_instead = original.request.clone();
    resolved_instead
        .settings
        .workspace
        .clone_from(&original.resolved_workspace);
    assert_ne!(original.request, resolved_instead);
    let replayed: ManagerWorkspace = serde_json::from_str(&serde_json::to_string(&manager)?)?;
    assert_eq!(replayed.creation_receipt(), Some(original));
    Ok(())
}

#[test]
fn manager_workspace_creation_failed_changes_and_historical_decisions_preserve_original_receipt()
-> TestResult {
    let mut manager = fixture()?;
    let original = manager.clone();
    assert!(
        manager
            .revise(
                0,
                &[
                    WorkspaceChange::UpdateProfile {
                        name: "would change".into(),
                        agent: Agent::Codex
                    },
                    WorkspaceChange::LinkProject {
                        project_id: "missing".into(),
                        agent: None
                    }
                ],
                &catalog()?
            )
            .is_err()
    );
    assert_eq!(manager, original);
    assert!(manager.transact(9, decision()).is_err());
    assert_eq!(manager, original);
    let saved = manager.transact(0, decision())?;
    let committed = manager.clone();
    let mut retry = decision();
    retry.expected_revision = 999;
    retry.changes.clear();
    assert_eq!(manager.transact(999, retry)?, saved);
    assert_eq!(manager, committed);
    assert_eq!(manager.creation_receipt(), original.creation_receipt());
    assert_eq!(serde_json::to_value(manager)?["version"], 3);
    Ok(())
}
