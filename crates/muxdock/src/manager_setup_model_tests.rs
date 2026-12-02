use super::*;
use muxdock_core::manager::Agent;
use muxdock_core::manager_workspace::WorkspaceChange;
use std::fmt::Write;
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    directory: tempfile::TempDir,
    store: FileManagerWorkspaces,
    source: PathBuf,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let source = directory.path().join("projects.toml");
        write_catalog(&source, &["alpha", "beta"])?;
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        Ok(Self {
            directory,
            store,
            source,
        })
    }
    fn target(&self, manager: Option<ManagerId>) -> Target {
        Target {
            registry: self.store.root().into(),
            catalog_path: Some(self.source.clone()),
            manager,
        }
    }
    fn model(&self, manager: Option<ManagerId>) -> Result<SetupModel, Box<dyn std::error::Error>> {
        let mut model = SetupModel::default();
        let effect = model.open(self.target(manager));
        let result = settle(&mut model, effect)?;
        assert!(matches!(result, Effect::None));
        Ok(model)
    }
    fn draft(&self, model: &mut SetupModel) {
        let generation = model.generation();
        model.action(generation, Action::SetName("  original Manager  ".into()));
        model.action(
            generation,
            Action::SetWorkspace(
                self.directory
                    .path()
                    .join("management")
                    .display()
                    .to_string(),
            ),
        );
        model.action(generation, Action::SelectAgent(Agent::ClaudeCode));
        model.action(generation, Action::ToggleProject("alpha".into()));
    }
    fn manager(&self) -> Result<ManagerId, Box<dyn std::error::Error>> {
        let source = VerifiedProjectCatalog::load(&self.source)?;
        let intent = setup::prepare_create(
            ManagerSettings {
                name: "existing Manager".into(),
                workspace: self.directory.path().join("existing-management"),
                agent: Agent::Codex,
            },
            vec![CreationProject {
                project_id: "alpha".into(),
                agent: Some(Agent::OpenCode),
            }],
            Some(&source),
        )?;
        Ok(setup::create_manager(&self.store, &intent)?.manager_id)
    }
}
fn write_catalog(path: &std::path::Path, ids: &[&str]) -> TestResult {
    let mut text = String::from("version=2\n");
    for id in ids {
        writeln!(
            text,
            "[[project]]\nid='{id}'\nname='{id}'\npath='/unused-{id}'\ntarget='local'"
        )?;
    }
    fs::write(path, text)?;
    Ok(())
}
fn load(effect: Effect) -> Result<Job, Box<dyn std::error::Error>> {
    if let Effect::Load(job) = effect {
        Ok(job)
    } else {
        Err("expected worker".into())
    }
}
fn picker(effect: Effect) -> Result<PickerToken, Box<dyn std::error::Error>> {
    if let Effect::ChooseWorkspace(token) = effect {
        Ok(token)
    } else {
        Err("expected picker".into())
    }
}
fn settle(
    model: &mut SetupModel,
    mut effect: Effect,
) -> Result<Effect, Box<dyn std::error::Error>> {
    for _ in 0..3 {
        if let Effect::Load(job) = effect {
            effect = model.apply(job.run());
        } else {
            return Ok(effect);
        }
    }
    Err("unexpected worker loop".into())
}
fn request_id(model: &SetupModel) -> Result<String, Box<dyn std::error::Error>> {
    if let Some(Frozen::Create { intent, .. }) = &model.frozen {
        Ok(intent.request_id().into())
    } else {
        Err("missing frozen creation".into())
    }
}

#[test]
fn manager_setup_model_open_reads_explicit_source_without_creating_registry_and_edits_keep_generation()
-> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(&f.source)?;
    let mut model = f.model(None)?;
    assert!(model.visible());
    assert_eq!(model.state().projects.len(), 2);
    assert!(model.state().catalog_ready);
    assert!(!f.store.root().exists());
    let generation = model.generation();
    f.draft(&mut model);
    assert_eq!(model.generation(), generation);
    assert_eq!(model.state().name, "  original Manager  ");
    assert!(model.state().can_save());
    assert_eq!(fs::read(&f.source)?, before);
    Ok(())
}

#[test]
fn manager_setup_model_create_saves_profile_and_selected_members_without_native_work() -> TestResult
{
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    let original_id = request_id(&model)?;
    assert_eq!(model.state().stage, Stage::Saving);
    assert!(matches!(
        model.action(model.generation(), Action::Save),
        Effect::None
    ));
    assert!(matches!(
        model.action(model.generation(), Action::SetName("late overwrite".into())),
        Effect::None
    ));
    let effect = model.apply(job.run());
    let Effect::Saved {
        target,
        manager_id,
        reconciled,
    } = effect
    else {
        return Err("missing saved result".into());
    };
    assert_eq!(target, f.target(None));
    assert!(!reconciled);
    let saved = f.store.load(&manager_id)?;
    assert_eq!(
        saved.creation_receipt().ok_or("receipt")?.request_id,
        original_id
    );
    assert_eq!(saved.settings().name, "  original Manager  ");
    assert_eq!(saved.projects().len(), 1);
    assert!(saved.projects().contains_key("alpha"));
    assert!(saved.ledger().tasks().is_empty());
    assert!(saved.ledger().runs().is_empty());
    Ok(())
}

#[test]
fn manager_setup_model_legacy_lost_create_response_retries_after_catalog_and_workspace_disappear()
-> TestResult {
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    let request = request_id(&model)?;
    // Preserve the original inline-storage recovery contract: its workspace
    // was separate from the authoritative record and can disappear independently.
    let Some(Frozen::Create { intent, .. }) = model.frozen.as_ref() else {
        return Err("missing legacy creation intent".into());
    };
    setup::create_manager(&f.store, intent)?;
    let committed = job.clone().run();
    let Ok(ResultData::Saved { manager_id, .. }) = &committed.result else {
        return Err("fixture save failed".into());
    };
    let manager_id = manager_id.clone();
    model.apply(Completion::worker_failed(job.token()));
    assert_eq!(model.state().stage, Stage::FailedUnknown);
    model.hide();
    let other = Fixture::new()?;
    assert!(matches!(model.open(other.target(None)), Effect::None));
    assert_eq!(model.target, Some(f.target(None)));
    assert_eq!(request_id(&model)?, request);
    fs::remove_file(&f.source)?;
    fs::remove_dir(f.directory.path().join("management"))?;
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    assert_eq!(request_id(&model)?, request);
    let Effect::Saved {
        manager_id: retried,
        reconciled,
        ..
    } = model.apply(retry.run())
    else {
        return Err("retry did not reconcile exact creation".into());
    };
    assert_eq!(retried, manager_id);
    assert!(!reconciled);
    assert_eq!(f.store.list()?.len(), 1);
    assert!(!f.source.exists());
    assert!(!f.directory.path().join("management").exists());
    assert!(!other.store.root().exists());
    Ok(())
}

#[test]
fn manager_setup_model_hidden_inflight_save_completes_only_original_target() -> TestResult {
    let f = Fixture::new()?;
    let other = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    let token = job.token();
    model.hide();
    assert!(matches!(model.open(other.target(None)), Effect::None));
    assert_eq!(model.state().stage, Stage::Saving);
    assert_eq!(
        model.state().registry_label,
        Some(f.store.root().display().to_string())
    );
    let mut wrong = token.clone();
    wrong.target = other.target(None);
    model.apply(Completion::worker_failed(wrong));
    assert_eq!(model.running, Some(token));
    model.hide();
    let Effect::Saved { target, .. } = model.apply(job.run()) else {
        return Err("hidden save lost completion".into());
    };
    assert_eq!(target, f.target(None));
    assert!(!model.visible());
    assert!(!other.store.root().exists());
    Ok(())
}

#[test]
fn manager_setup_model_unknown_add_reconciles_present_ids_without_claiming_original_receipt()
-> TestResult {
    let f = Fixture::new()?;
    let id = f.manager()?;
    let mut model = f.model(Some(id.clone()))?;
    model.action(model.generation(), Action::ToggleProject("beta".into()));
    let job = load(model.action(model.generation(), Action::Save))?;
    let result = job.clone().run();
    assert!(matches!(
        result.result,
        Ok(ResultData::Saved {
            reconciled: false,
            ..
        })
    ));
    model.apply(Completion::worker_failed(job.token()));
    let source = VerifiedProjectCatalog::load(&f.source)?;
    let current = f.store.load(&id)?;
    f.store.revise(
        &id,
        current.revision(),
        &[WorkspaceChange::UpdateProfile {
            name: "later user name".into(),
            agent: Agent::OpenCode,
        }],
        source.catalog(),
    )?;
    let before = fs::read(f.store.root().join(format!("{}.json", id.as_str())))?;
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    let Effect::Saved {
        manager_id,
        reconciled,
        ..
    } = model.apply(retry.run())
    else {
        return Err("add was not reconciled".into());
    };
    assert_eq!(manager_id, id);
    assert!(reconciled);
    let saved = f.store.load(&id)?;
    assert_eq!(saved.settings().name, "later user name");
    assert_eq!(saved.projects()["alpha"].agent, Some(Agent::OpenCode));
    assert_eq!(
        fs::read(f.store.root().join(format!("{}.json", id.as_str())))?,
        before
    );
    Ok(())
}

#[test]
fn manager_setup_model_unknown_add_with_new_configuration_requires_explicit_reload() -> TestResult {
    let f = Fixture::new()?;
    let id = f.manager()?;
    let mut model = f.model(Some(id.clone()))?;
    model.action(model.generation(), Action::ToggleProject("beta".into()));
    let job = load(model.action(model.generation(), Action::Save))?;
    model.apply(Completion::worker_failed(job.token()));
    let source = VerifiedProjectCatalog::load(&f.source)?;
    f.store.revise(
        &id,
        0,
        &[WorkspaceChange::UpdateProfile {
            name: "independent change".into(),
            agent: Agent::Codex,
        }],
        source.catalog(),
    )?;
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    model.apply(retry.run());
    assert_eq!(model.state().error, Some(ui::SetupError::Conflict));
    assert_eq!(model.state().stage, Stage::Editing);
    assert!(matches!(
        model.action(model.generation(), Action::Save),
        Effect::None
    ));
    assert!(!f.store.load(&id)?.projects().contains_key("beta"));
    let effect = model.action(model.generation(), Action::ReloadCatalog);
    settle(&mut model, effect)?;
    assert!(
        model
            .state()
            .projects
            .iter()
            .any(|p| p.id == "beta" && p.selected)
    );
    let job = load(model.action(model.generation(), Action::Save))?;
    assert!(matches!(
        model.apply(job.run()),
        Effect::Saved {
            reconciled: false,
            ..
        }
    ));
    assert_eq!(f.store.load(&id)?.settings().name, "independent change");
    Ok(())
}

#[test]
fn manager_setup_model_reload_retains_missing_selection_and_too_large_is_not_empty_success()
-> TestResult {
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    write_catalog(&f.source, &["beta"])?;
    let effect = model.action(model.generation(), Action::ReloadCatalog);
    settle(&mut model, effect)?;
    assert_eq!(model.state().error, Some(ui::SetupError::Conflict));
    assert!(
        model
            .state()
            .projects
            .iter()
            .any(|p| p.id == "alpha" && p.selected)
    );
    assert!(matches!(
        model.action(model.generation(), Action::Save),
        Effect::None
    ));
    let names: Vec<_> = (0..=MAX_PROJECTS).map(|n| format!("p{n}")).collect();
    write_catalog(
        &f.source,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let effect = model.action(model.generation(), Action::ReloadCatalog);
    settle(&mut model, effect)?;
    assert_eq!(model.state().error, Some(ui::SetupError::TooLarge));
    assert!(
        model
            .state()
            .projects
            .iter()
            .any(|p| p.id == "alpha" && p.selected)
    );
    assert!(model.state().projects.len() <= MAX_PROJECTS);
    assert!(!f.store.root().exists());
    Ok(())
}

#[test]
fn manager_setup_model_missing_catalog_allows_only_explicit_empty_creation() -> TestResult {
    let f = Fixture::new()?;
    fs::remove_file(&f.source)?;
    let mut model = f.model(None)?;
    assert_eq!(model.state().error, Some(ui::SetupError::UnreadyCatalog));
    assert!(!model.state().catalog_ready);
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    let Effect::Saved { manager_id, .. } = model.apply(job.run()) else {
        return Err("empty create failed".into());
    };
    let saved = f.store.load(&manager_id)?;
    assert!(saved.projects().is_empty());
    assert!(saved.creation_receipt().ok_or("receipt")?.catalog.is_none());
    assert!(!f.source.exists());
    Ok(())
}

#[test]
fn manager_setup_model_stale_reads_actions_and_pickers_cannot_retarget_draft() -> TestResult {
    let first = Fixture::new()?;
    let second = Fixture::new()?;
    let mut model = SetupModel::default();
    let old = load(model.open(first.target(None)))?;
    let old_generation = model.generation();
    assert!(matches!(model.open(second.target(None)), Effect::None));
    assert!(matches!(
        model.action(old_generation, Action::SetName("old scope".into())),
        Effect::None
    ));
    let effect = model.apply(old.run());
    settle(&mut model, effect)?;
    assert_eq!(model.target, Some(second.target(None)));
    assert!(model.state().name.is_empty());
    let token = picker(model.action(model.generation(), Action::BrowseWorkspace))?;
    model.action(
        model.generation(),
        Action::SetWorkspace(second.directory.path().join("typed").display().to_string()),
    );
    model.picker_finished(&token, Some(first.directory.path().join("late-picked")));
    assert!(model.state().workspace.ends_with("typed"));
    let token = picker(model.action(model.generation(), Action::BrowseWorkspace))?;
    model.hide();
    model.picker_finished(&token, Some(first.directory.path().join("hidden-picked")));
    assert!(model.state().workspace.ends_with("typed"));
    assert!(!first.store.root().exists());
    assert!(!second.store.root().exists());
    Ok(())
}

#[test]
fn manager_setup_model_unknown_add_with_unchanged_configuration_retries_original_cas() -> TestResult
{
    let f = Fixture::new()?;
    let id = f.manager()?;
    let mut model = f.model(Some(id.clone()))?;
    model.action(model.generation(), Action::ToggleProject("beta".into()));
    let job = load(model.action(model.generation(), Action::Save))?;
    model.apply(Completion::worker_failed(job.token()));
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    assert!(matches!(
        model.apply(retry.run()),
        Effect::Saved {
            reconciled: false,
            ..
        }
    ));
    assert!(f.store.load(&id)?.projects().contains_key("beta"));
    Ok(())
}

#[test]
fn manager_setup_model_missing_catalog_members_remain_read_only_and_preserve_saved_agents()
-> TestResult {
    let f = Fixture::new()?;
    let id = f.manager()?;
    write_catalog(&f.source, &["beta"])?;
    let path = f.store.root().join(format!("{}.json", id.as_str()));
    let before = fs::read(&path)?;
    let mut model = f.model(Some(id.clone()))?;
    let missing = model
        .state()
        .projects
        .iter()
        .find(|project| project.id == "alpha")
        .ok_or("missing saved link")?;
    assert!(missing.linked && missing.selected);
    assert_eq!(missing.name, "alpha");
    assert!(missing.location.is_empty());
    assert_eq!(model.state().error, None);
    model.action(model.generation(), Action::ToggleProject("alpha".into()));
    assert!(
        model
            .state()
            .projects
            .iter()
            .any(|project| project.id == "alpha" && project.linked && project.selected)
    );
    assert!(matches!(
        model.action(model.generation(), Action::Save),
        Effect::None
    ));
    assert_eq!(fs::read(&path)?, before);
    model.action(model.generation(), Action::ToggleProject("beta".into()));
    let save = load(model.action(model.generation(), Action::Save))?;
    assert!(matches!(model.apply(save.run()), Effect::Saved { .. }));
    let saved = f.store.load(&id)?;
    assert_eq!(saved.projects().len(), 2);
    assert_eq!(saved.projects()["alpha"].agent, Some(Agent::OpenCode));
    fs::remove_file(&f.source)?;
    let unavailable = f.model(Some(id))?;
    assert_eq!(
        unavailable.state().error,
        Some(ui::SetupError::UnreadyCatalog)
    );
    assert_eq!(unavailable.state().projects.len(), 2);
    assert!(
        unavailable
            .state()
            .projects
            .iter()
            .all(|project| project.linked && project.selected)
    );
    assert!(!unavailable.state().can_save());
    Ok(())
}

#[test]
fn manager_setup_model_saved_missing_links_count_toward_display_limit_and_never_unlink()
-> TestResult {
    let f = Fixture::new()?;
    let id = f.manager()?;
    let ids: Vec<_> = (0..MAX_PROJECTS).map(|n| format!("current-{n}")).collect();
    write_catalog(
        &f.source,
        &ids.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let path = f.store.root().join(format!("{}.json", id.as_str()));
    let before = fs::read(&path)?;
    let mut model = f.model(Some(id.clone()))?;
    assert_eq!(model.state().error, Some(ui::SetupError::TooLarge));
    assert!(model.state().projects.len() <= MAX_PROJECTS);
    assert!(
        model
            .state()
            .projects
            .iter()
            .any(|project| project.id == "alpha" && project.linked && project.selected)
    );
    assert!(!model.state().can_save());
    model.action(model.generation(), Action::ToggleProject("alpha".into()));
    assert!(matches!(
        model.action(model.generation(), Action::Save),
        Effect::None
    ));
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(
        f.store.load(&id)?.projects()["alpha"].agent,
        Some(Agent::OpenCode)
    );
    Ok(())
}

#[test]
fn manager_setup_model_home_lost_response_survives_catalog_loss_without_rewriting_state()
-> TestResult {
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    let completed = job.clone().run();
    let Ok(ResultData::Saved { manager_id, .. }) = completed.result else {
        return Err("home creation failed".into());
    };
    let record = f.directory.path().join("management/.muxdock/manager.json");
    let before = fs::read(&record)?;
    model.apply(Completion::worker_failed(job.token()));
    fs::remove_file(&f.source)?;
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    let Effect::Saved {
        manager_id: recovered,
        ..
    } = model.apply(retry.run())
    else {
        return Err("home retry failed".into());
    };
    assert_eq!(recovered, manager_id);
    assert_eq!(fs::read(record)?, before);
    assert_eq!(f.store.list()?.len(), 1);
    assert!(!f.source.exists());
    Ok(())
}

#[test]
fn manager_setup_model_home_lost_record_never_rebuilds_on_uncertain_retry() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    let job = load(model.action(model.generation(), Action::Save))?;
    assert!(job.clone().run().result.is_ok());
    let record = f.directory.path().join("management/.muxdock/manager.json");
    model.apply(Completion::worker_failed(job.token()));
    fs::remove_file(&record)?;
    let retry = load(model.action(model.generation(), Action::RetryFrozen))?;
    assert!(matches!(model.apply(retry.run()), Effect::None));
    assert_eq!(model.state().stage, Stage::FailedUnknown);
    assert!(!record.exists());
    Ok(())
}

#[test]
fn manager_setup_model_storage_overlap_has_specific_editable_error() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.model(None)?;
    f.draft(&mut model);
    model.action(
        model.generation(),
        Action::SetWorkspace(f.store.root().display().to_string()),
    );
    let job = load(model.action(model.generation(), Action::Save))?;
    assert!(matches!(model.apply(job.run()), Effect::None));
    assert_eq!(
        model.state().error,
        Some(ui::SetupError::DirectoryOverlapsStorage)
    );
    assert_eq!(model.state().stage, Stage::Editing);
    assert!(model.frozen.is_none());
    assert!(f.store.list()?.is_empty());
    model.action(
        model.generation(),
        Action::SetWorkspace(
            f.directory
                .path()
                .join("corrected-manager")
                .display()
                .to_string(),
        ),
    );
    let save = load(model.action(model.generation(), Action::Save))?;
    assert!(matches!(model.apply(save.run()), Effect::Saved { .. }));
    Ok(())
}
