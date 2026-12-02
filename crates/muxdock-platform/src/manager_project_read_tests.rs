//! Saved membership projection only; no catalog/native availability lookup.
use super::*;
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};
use serde_json::json;

fn saved_file(path: &std::path::Path) -> std::io::Result<(Vec<u8>, std::time::SystemTime)> {
    Ok((fs::read(path)?, fs::metadata(path)?.modified()?))
}
fn entries(root: &std::path::Path) -> std::io::Result<Vec<std::ffi::OsString>> {
    let mut names = fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    Ok(names)
}

#[test]
fn manager_read_project_memberships_are_fixed_scope_saved_facts_without_catalog_or_lock()
-> TestResult {
    let f = Fixture::new()?;
    let catalog_path = f.dir.path().join("projects.toml");
    let text = "version=2\n[[project]]\nid='alpha'\nname='alpha'\npath='/removed-project'\ntarget='local'\n";
    fs::write(&catalog_path, text)?;
    let catalog = parse_catalog(text)?;
    let before = f.store.load(&f.id)?;
    f.store.revise(
        &f.id,
        before.revision(),
        &[WorkspaceChange::LinkProject {
            project_id: "alpha".into(),
            agent: Some(Agent::Codex),
        }],
        &catalog,
    )?;
    let other = f.store.create(ManagerSettings {
        name: "other scope".into(),
        workspace: f.dir.path().join("other-manager"),
        agent: Agent::OpenCode,
    })?;
    let other_catalog = parse_catalog(
        "version=2\n[[project]]\nid='other-project'\nname='other'\npath='/another-missing-project'\ntarget='local'\n",
    )?;
    f.store.revise(
        other.id(),
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "other-project".into(),
            agent: Some(Agent::OpenCode),
        }],
        &other_catalog,
    )?;
    fs::remove_file(&catalog_path)?;
    let original = f.store.load(&f.id)?;
    let path = f.path();
    let bytes = saved_file(&path)?;
    let files = entries(f.store.root())?;
    let held = acquire_lock(&path)?;
    let view = f.reader().read(ReadQuery::Overview {})?;
    assert_eq!(view.view_version, 1); // Additive field; established scalar counts keep their wire types.
    assert!(view.snapshot_only && view.next_cursor.is_none());
    assert_eq!(view.data["linked_projects"], 2);
    assert_eq!(
        view.data["project_memberships"],
        json!({"alpha":{"agent":"Codex"},"beta":{"agent":null}})
    );
    assert_eq!(view.data["manager_id"], f.id.as_str());
    assert_eq!(view.data["local_native_launch_attempts"], 0);
    assert!(
        view.data["project_memberships"]
            .get("other-project")
            .is_none()
    );
    assert!(serde_json::to_vec(&view)?.len() <= MAX_VIEW_BYTES);
    assert_eq!(saved_file(&path)?, bytes);
    assert_eq!(entries(f.store.root())?, files);
    assert_eq!(f.store.load(&f.id)?, original);
    assert!(!catalog_path.exists());
    drop(held);
    Ok(())
}

#[test]
fn manager_read_project_memberships_empty_manager_returns_empty_map_without_new_files() -> TestResult
{
    let f = Fixture::new()?;
    let empty = f.store.create(ManagerSettings {
        name: "empty".into(),
        workspace: f.dir.path().join("empty-manager"),
        agent: Agent::ClaudeCode,
    })?;
    let path = f.store.root().join(format!("{}.json", empty.id().as_str()));
    let lock = PathBuf::from(format!("{}.lock", path.display()));
    assert!(!lock.exists());
    let original = saved_file(&path)?;
    let files = entries(f.store.root())?;
    let reader = ManagerReader::new(f.store.clone(), empty.id().clone());
    let view = reader.read(ReadQuery::Overview {})?;
    assert_eq!(view.data["project_memberships"], json!({}));
    assert_eq!(view.data["linked_projects"], 0);
    assert_eq!(view.data["runs"], 0);
    assert!(view.snapshot_only);
    assert_eq!(saved_file(&path)?, original);
    assert_eq!(entries(f.store.root())?, files);
    assert!(!lock.exists());
    Ok(())
}

#[test]
fn manager_read_project_memberships_preserve_exact_ids_and_bound_json_escaping() -> TestResult {
    let f = Fixture::new()?;
    let exact = "  项目\"\\\n🦀".to_owned();
    let large = format!("escaped-{}", "\"".repeat(MAX_VIEW_BYTES / 2));
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![
            ProjectSpec {
                id: exact.clone(),
                name: "exact".into(),
                target: ProjectTargetSpec::Local,
                path: "/missing-exact".into(),
            },
            ProjectSpec {
                id: large.clone(),
                name: "large".into(),
                target: ProjectTargetSpec::Local,
                path: "/missing-large".into(),
            },
        ],
    };
    let saved = f.store.load(&f.id)?;
    let small = f.store.revise(
        &f.id,
        saved.revision(),
        &[WorkspaceChange::LinkProject {
            project_id: exact.clone(),
            agent: Some(Agent::OpenCode),
        }],
        &catalog,
    )?;
    let view = f.reader().read(ReadQuery::Overview {})?;
    assert_eq!(
        view.data["project_memberships"][&exact],
        json!({"agent":"OpenCode"})
    );
    let parsed: Value = serde_json::from_slice(&serde_json::to_vec(&view)?)?;
    assert_eq!(
        parsed["data"]["project_memberships"][&exact],
        view.data["project_memberships"][&exact]
    );
    assert_eq!(view.data["linked_projects"], 3);
    assert!(large.len() < MAX_VIEW_BYTES);
    f.store.revise(
        &f.id,
        small.revision(),
        &[WorkspaceChange::LinkProject {
            project_id: large,
            agent: None,
        }],
        &catalog,
    )?;
    let before = saved_file(&f.path())?;
    let snapshot = f.store.load(&f.id)?;
    assert_eq!(
        f.reader().read(ReadQuery::Overview {}),
        Err(ReadError::TooLarge)
    );
    assert_eq!(saved_file(&f.path())?, before);
    assert_eq!(f.store.load(&f.id)?, snapshot);
    Ok(())
}
