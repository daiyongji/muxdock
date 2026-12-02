//! Self-created catalogs/registries only. No Agent, global paths or project memory.
use super::*;
use muxdock_core::manager::Agent;
use std::cell::Cell;
use std::time::SystemTime;

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    directory: tempfile::TempDir,
    store: FileManagerWorkspaces,
    source_path: PathBuf,
    source: VerifiedProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let source_path = directory.path().join("projects.toml");
        let mut text = "version = 2\n".to_owned();
        for id in ["alpha", "beta"] {
            let path = directory.path().join(id);
            fs::create_dir(&path)?;
            let path = serde_json::to_string(path.to_str().ok_or("fixture path not UTF-8")?)?;
            write!(
                text,
                "\n[[project]]\nid = \"{id}\"\nname = \"{id}\"\ntarget = \"local\"\npath = {path}\n"
            )?;
        }
        fs::write(&source_path, text)?;
        let source = VerifiedProjectCatalog::load(&source_path)?;
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        Ok(Self {
            directory,
            store,
            source_path,
            source,
        })
    }
    fn settings(&self) -> ManagerSettings {
        ManagerSettings {
            name: "  fixture Manager  ".into(),
            workspace: self.directory.path().join("management"),
            agent: Agent::ClaudeCode,
        }
    }
    fn intent(&self) -> Result<PreparedCreateIntent, SetupError> {
        prepare_create(
            self.settings(),
            vec![
                CreationProject {
                    project_id: "alpha".into(),
                    agent: Some(Agent::Codex),
                },
                CreationProject {
                    project_id: "beta".into(),
                    agent: None,
                },
            ],
            Some(&self.source),
        )
    }
    fn file(&self, id: &ManagerId) -> PathBuf {
        self.store.root().join(format!("{}.json", id.as_str()))
    }
}
fn fingerprint(path: &Path) -> io::Result<(Vec<u8>, SystemTime)> {
    Ok((fs::read(path)?, fs::metadata(path)?.modified()?))
}
fn json_records(store: &FileManagerWorkspaces) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(store.root())?
        .filter_map(|entry| match entry {
            Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "json") => {
                Some(Ok(entry.path()))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

#[test]
fn manager_setup_catalog_requires_existing_bounded_regular_v2_source() -> TestResult {
    let f = Fixture::new()?;
    let original = fingerprint(&f.source_path)?;
    assert_eq!(f.source.catalog().projects.len(), 2);
    assert_eq!(f.source.path(), fs::canonicalize(&f.source_path)?);
    let missing = f.directory.path().join("missing.toml");
    assert_eq!(
        VerifiedProjectCatalog::load(&missing)
            .err()
            .ok_or("expected setup error")?,
        SetupError::CatalogUnavailable
    );
    assert!(!missing.exists());
    assert_eq!(
        VerifiedProjectCatalog::load(f.directory.path())
            .err()
            .ok_or("expected setup error")?,
        SetupError::CatalogUnavailable
    );
    for text in ["", "version = 1\n", "not a catalog"] {
        let invalid = f.directory.path().join("invalid.toml");
        fs::write(&invalid, text)?;
        assert_eq!(
            VerifiedProjectCatalog::load(&invalid)
                .err()
                .ok_or("expected setup error")?,
            SetupError::CatalogNotV2
        );
        assert_eq!(fs::read_to_string(invalid)?, text);
    }
    let large = f.directory.path().join("large.toml");
    File::create(&large)?.set_len(u64::try_from(MAX_SETUP_CATALOG_BYTES)? + 1)?;
    assert_eq!(
        VerifiedProjectCatalog::load(&large)
            .err()
            .ok_or("expected setup error")?,
        SetupError::TooLarge
    );
    let minimal = f.directory.path().join("minimal.toml");
    fs::write(&minimal, b"version = 2\n")?;
    assert_eq!(
        VerifiedProjectCatalog::load(&minimal)?.source.fingerprint,
        "436f6de28726501973ddd9fb91fa92c6ec6225e5c28d8fbdb698dc1720e43714"
    );
    fs::create_dir(f.store.root())?;
    for index in 0..4 {
        fs::write(
            f.store.root().join(format!("non-json-{index}.txt")),
            b"unchanged",
        )?;
    }
    assert_eq!(
        scan_registry_limited(&f.store, &f.intent()?, 3)
            .err()
            .ok_or("expected setup error")?,
        SetupError::TooLarge
    );
    assert!(
        scan_registry_limited(&f.store, &f.intent()?, 4)?
            .0
            .is_none()
    );
    assert_eq!(fs::read_dir(f.store.root())?.count(), 4);
    assert_eq!(fingerprint(&f.source_path)?, original);
    assert!(!f.directory.path().join("projects.toml.v1.bak").exists());
    Ok(())
}

#[test]
fn manager_setup_one_snapshot_contains_original_receipt_and_all_initial_members() -> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let workspace = f.settings().workspace;
    fs::create_dir(&workspace)?;
    let existing = workspace.join("keep.txt");
    fs::write(&existing, "existing project file")?;
    let source_before = fingerprint(&f.source_path)?;
    let writes = Cell::new(0);
    let created = create_with(&f.store, &intent, |path, manager| {
        writes.set(writes.get() + 1);
        assert_eq!(manager.revision(), 0);
        assert_eq!(manager.projects().len(), 2);
        assert!(manager.ledger().history().is_empty());
        assert_eq!(
            manager.creation_receipt().map(|r| r.request_id.as_str()),
            Some(intent.request_id())
        );
        write_document(path, manager, true)
    })?;
    assert_eq!(writes.get(), 1);
    assert!(!created.historical);
    let saved = f.store.load(&created.manager_id)?;
    assert_eq!(saved.settings().workspace, fs::canonicalize(&workspace)?);
    assert_eq!(saved.settings().name, "  fixture Manager  ");
    assert_eq!(saved.projects()["alpha"].agent, Some(Agent::Codex));
    assert_eq!(saved.projects()["beta"].agent, None);
    assert_eq!(saved.creation_receipt(), Some(&created.receipt));
    assert_eq!(serde_json::to_value(&saved)?["version"], 3);
    assert_eq!(json_records(&f.store)?.len(), 1);
    assert_eq!(fs::read_to_string(existing)?, "existing project file");
    assert_eq!(fs::read_dir(workspace)?.count(), 1);
    assert_eq!(fingerprint(&f.source_path)?, source_before);
    Ok(())
}

#[test]
fn manager_setup_historical_retry_ignores_later_profile_members_and_missing_original_paths()
-> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let first = create_manager(&f.store, &intent)?;
    let modified = f.store.revise(
        &first.manager_id,
        0,
        &[
            WorkspaceChange::UpdateProfile {
                name: "later name".into(),
                agent: Agent::OpenCode,
            },
            WorkspaceChange::UnlinkProject {
                project_id: "alpha".into(),
            },
        ],
        f.source.catalog(),
    )?;
    let saved = fingerprint(&f.file(&first.manager_id))?;
    fs::rename(
        &first.receipt.resolved_workspace,
        f.directory.path().join("moved-workspace"),
    )?;
    fs::remove_file(&f.source_path)?;
    let save_calls = Cell::new(0);
    let retry = create_with(&f.store, &intent, |_, _| {
        save_calls.set(save_calls.get() + 1);
        Err(ManagerStoreError::Io(io::Error::other(
            "unexpected historical save",
        )))
    });
    assert_eq!(save_calls.get(), 0);
    let retry = retry?;
    assert!(retry.historical);
    assert_eq!(retry.manager_id, first.manager_id);
    assert_eq!(retry.receipt, first.receipt);
    assert_eq!(f.store.load(&retry.manager_id)?, modified);
    assert_eq!(fingerprint(&f.file(&retry.manager_id))?, saved);
    assert!(!intent.request.settings.workspace.exists());
    assert!(!f.source_path.exists());
    assert_eq!(json_records(&f.store)?.len(), 1);
    Ok(())
}

#[test]
fn manager_setup_same_request_id_with_changed_frozen_payload_is_a_conflict() -> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let first = create_manager(&f.store, &intent)?;
    let before = fingerprint(&f.file(&first.manager_id))?;
    fs::remove_file(&f.source_path)?;
    for field in 0..5 {
        let mut changed = intent.clone();
        match field {
            0 => changed.request.settings.name.push_str(" changed"),
            1 => changed.request.settings.workspace = f.directory.path().join("never-create"),
            2 => changed.request.settings.agent = Agent::OpenCode,
            3 => changed.request.initial_projects.reverse(),
            _ => {
                changed
                    .catalog
                    .as_mut()
                    .ok_or("source missing")?
                    .source
                    .fingerprint = "0".repeat(64);
            }
        }
        assert_eq!(
            create_manager(&f.store, &changed)
                .err()
                .ok_or("expected setup error")?,
            SetupError::RequestConflict
        );
    }
    assert!(!f.directory.path().join("never-create").exists());
    assert_eq!(fingerprint(&f.file(&first.manager_id))?, before);
    Ok(())
}

#[test]
fn manager_setup_catalog_change_blocks_new_save_but_same_intent_can_retry_restored_source()
-> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let original = fs::read(&f.source_path)?;
    let mut changed = original.clone();
    changed.extend_from_slice(b"\n# changed since selection\n");
    fs::write(&f.source_path, &changed)?;
    assert_eq!(
        create_manager(&f.store, &intent)
            .err()
            .ok_or("expected setup error")?,
        SetupError::CatalogChanged
    );
    assert!(json_records(&f.store)?.is_empty());
    assert!(!intent.request.settings.workspace.exists());
    assert_eq!(fs::read(&f.source_path)?, changed);
    fs::write(&f.source_path, original)?;
    assert_eq!(
        create_manager(&f.store, &intent)?.receipt.request_id,
        intent.request_id()
    );
    Ok(())
}

#[test]
fn manager_setup_save_failure_and_lost_response_do_not_fabricate_or_duplicate_creation()
-> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let failed = create_with(&f.store, &intent, |_, manager| {
        assert_eq!(manager.projects().len(), 2);
        Err(ManagerStoreError::Io(io::Error::other(
            "injected save failure",
        )))
    });
    assert_eq!(
        failed.err().ok_or("expected setup error")?,
        SetupError::Unavailable
    );
    assert!(json_records(&f.store)?.is_empty());
    assert_eq!(fs::read_dir(&intent.request.settings.workspace)?.count(), 0);
    let lost = create_with(&f.store, &intent, |path, manager| {
        write_document(path, manager, true)?;
        Err(ManagerStoreError::Io(io::Error::other(
            "injected response loss after save",
        )))
    });
    assert_eq!(
        lost.err().ok_or("expected setup error")?,
        SetupError::Unavailable
    );
    let records = json_records(&f.store)?;
    assert_eq!(records.len(), 1);
    let saved = fingerprint(&records[0])?;
    fs::remove_file(&f.source_path)?;
    let recovered = create_manager(&f.store, &intent)?;
    assert!(recovered.historical);
    assert_eq!(fingerprint(&records[0])?, saved);
    assert_eq!(json_records(&f.store)?.len(), 1);
    Ok(())
}

#[test]
fn manager_setup_real_no_clobber_failure_preserves_a_racing_existing_record() -> TestResult {
    let f = Fixture::new()?;
    let intent = f.intent()?;
    let original = b"existing concurrent file must remain byte exact";
    let result = create_with(&f.store, &intent, |path, manager| {
        fs::write(path, original)?; // Test-controlled race after registry scan.
        write_document(path, manager, true)
    });
    assert_eq!(
        result.err().ok_or("expected setup error")?,
        SetupError::RequestConflict
    );
    let records = json_records(&f.store)?;
    assert_eq!(records.len(), 1);
    assert_eq!(fs::read(&records[0])?, original);
    Ok(())
}

#[test]
fn manager_setup_canonical_workspace_and_registry_lock_prevent_duplicate_registration() -> TestResult
{
    let f = Fixture::new()?;
    let intent = f.intent()?;
    fs::create_dir_all(f.store.root())?;
    let lock = acquire_lock(&f.store.root().join("registry"))?;
    assert_eq!(
        create_manager(&f.store, &intent)
            .err()
            .ok_or("expected setup error")?,
        SetupError::Busy
    );
    assert!(!f.settings().workspace.exists());
    drop(lock);
    let first = create_manager(&f.store, &intent)?;
    let before = fingerprint(&f.file(&first.manager_id))?;
    let mut settings = f.settings();
    settings.workspace = f
        .directory
        .path()
        .join("alpha")
        .join("..")
        .join("management");
    let other = prepare_create(settings, vec![], None)?;
    assert_ne!(intent.request_id(), other.request_id());
    assert_eq!(
        create_manager(&f.store, &other)
            .err()
            .ok_or("expected setup error")?,
        SetupError::WorkspaceInUse
    );
    assert_eq!(json_records(&f.store)?.len(), 1);
    assert_eq!(fingerprint(&f.file(&first.manager_id))?, before);
    Ok(())
}

#[test]
fn manager_setup_add_projects_is_cas_and_preserves_existing_agent_and_creation_receipt()
-> TestResult {
    let f = Fixture::new()?;
    let intent = prepare_create(
        f.settings(),
        vec![CreationProject {
            project_id: "alpha".into(),
            agent: Some(Agent::OpenCode),
        }],
        Some(&f.source),
    )?;
    let created = create_manager(&f.store, &intent)?;
    let lock = f.store.locked(&created.manager_id)?;
    assert_eq!(
        add_projects(
            &f.store,
            &created.manager_id,
            0,
            &["beta".into()],
            &f.source
        )
        .err()
        .ok_or("expected setup error")?,
        SetupError::Busy
    );
    drop(lock);
    let added = add_projects(
        &f.store,
        &created.manager_id,
        0,
        &["alpha".into(), "beta".into()],
        &f.source,
    )?;
    assert_eq!(added.revision(), 1);
    assert_eq!(added.projects()["alpha"].agent, Some(Agent::OpenCode));
    assert_eq!(added.projects()["beta"].agent, None);
    assert_eq!(added.creation_receipt(), Some(&created.receipt));
    let later = f.store.revise(
        &created.manager_id,
        1,
        &[WorkspaceChange::UpdateProfile {
            name: "later host choice".into(),
            agent: Agent::Codex,
        }],
        f.source.catalog(),
    )?;
    let before = fingerprint(&f.file(&created.manager_id))?;
    assert_eq!(
        add_projects(
            &f.store,
            &created.manager_id,
            0,
            &["beta".into()],
            &f.source
        )
        .err()
        .ok_or("expected setup error")?,
        SetupError::StaleConfiguration
    );
    assert_eq!(f.store.load(&created.manager_id)?, later);
    assert_eq!(fingerprint(&f.file(&created.manager_id))?, before);
    Ok(())
}

#[test]
fn manager_setup_add_projects_checks_exact_catalog_before_saving_and_never_rewrites_existing()
-> TestResult {
    let f = Fixture::new()?;
    let created = create_manager(&f.store, &f.intent()?)?;
    let before = fingerprint(&f.file(&created.manager_id))?;
    let same = add_projects(
        &f.store,
        &created.manager_id,
        0,
        &["alpha".into()],
        &f.source,
    )?;
    assert_eq!(same.revision(), 0);
    assert_eq!(fingerprint(&f.file(&created.manager_id))?, before);
    let mut changed = fs::read(&f.source_path)?;
    changed.extend_from_slice(b"\n# concurrent edit\n");
    fs::write(&f.source_path, &changed)?;
    assert_eq!(
        add_projects(
            &f.store,
            &created.manager_id,
            0,
            &["beta".into()],
            &f.source
        )
        .err()
        .ok_or("expected setup error")?,
        SetupError::CatalogChanged
    );
    assert_eq!(fingerprint(&f.file(&created.manager_id))?, before);
    assert_eq!(fs::read(&f.source_path)?, changed);
    Ok(())
}

#[test]
fn manager_setup_registry_scan_preserves_legacy_bytes_and_rejects_downgraded_receipts() -> TestResult
{
    for version in [1, 2] {
        let f = Fixture::new()?;
        let legacy = f.store.create(ManagerSettings {
            name: "legacy".into(),
            workspace: f.directory.path().join("legacy"),
            agent: Agent::Codex,
        })?;
        let legacy_path = f.file(legacy.id());
        if version == 1 {
            let mut json = serde_json::to_value(&legacy)?;
            json["version"] = serde_json::json!(1);
            json.as_object_mut()
                .ok_or("snapshot missing")?
                .remove("native_launch_budget");
            fs::write(&legacy_path, serde_json::to_vec_pretty(&json)?)?;
        }
        let original = fingerprint(&legacy_path)?;
        let intent = f.intent()?;
        let new = create_manager(&f.store, &intent)?;
        assert_eq!(fingerprint(&legacy_path)?, original);
        let path = f.file(&new.manager_id);
        let mut downgraded = serde_json::to_value(f.store.load(&new.manager_id)?)?;
        downgraded["version"] = serde_json::json!(2);
        let bytes = serde_json::to_vec(&downgraded)?;
        fs::write(&path, &bytes)?;
        assert_eq!(
            create_manager(&f.store, &intent)
                .err()
                .ok_or("expected setup error")?,
            SetupError::Unavailable
        );
        assert_eq!(fs::read(&path)?, bytes);
        assert_eq!(fingerprint(&legacy_path)?, original);
    }
    Ok(())
}
