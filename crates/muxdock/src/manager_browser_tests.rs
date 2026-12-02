use super::*;
use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, ExecutionHost, GoalId, LocationSnapshot, OperationId,
    RunId, RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    MessageProcessing,
};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::parse_catalog;
use muxdock_ui::manager_panel::{DetailTitle, MessageFilter};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    ids: Vec<ManagerId>,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let mut ids = Vec::new();
        for name in ["First verified Manager", "Second verified Manager"] {
            let saved = store.create(ManagerSettings {
                name: name.into(),
                workspace: dir.path().join(name),
                agent: Agent::ClaudeCode,
            })?;
            let catalog = parse_catalog(
                "version=2\n[[project]]\nid='p'\nname='p'\npath='/nonexistent-original-browser-fixture'\ntarget='local'\n",
            )?;
            store.revise(
                saved.id(),
                0,
                &[WorkspaceChange::LinkProject {
                    project_id: "p".into(),
                    agent: None,
                }],
                &catalog,
            )?;
            ids.push(saved.id().clone());
        }
        let fixture = Self { dir, store, ids };
        for id in &fixture.ids {
            fixture.commit(
                id,
                vec![
                    goal("g00"),
                    Change::CreateTask {
                        id: TaskId("t".into()),
                        goal_id: Some(GoalId("g00".into())),
                        project_id: "p".into(),
                        spec: spec("original objective"),
                    },
                    Change::PrepareRun(RunRequest {
                        id: RunId("r".into()),
                        task_id: TaskId("t".into()),
                        task_revision: 1,
                        location: LocationSnapshot {
                            location_id: "old-location".into(),
                            version: 1,
                            host: ExecutionHost::Local,
                            directory: "/original/saved/path".into(),
                        },
                        session: SessionSnapshot {
                            agent: Agent::ClaudeCode,
                            launch_id: "original-launch".into(),
                            native_session_id: Some("saved-session".into()),
                        },
                        input: "  原始 input\r\n\tend\n".into(),
                    }),
                    Change::Message(MessageEvent::Append(MessageDraft {
                        id: MessageId("m".into()),
                        attribution: MessageAttribution {
                            task_id: TaskId("t".into()),
                            task_revision: 1,
                            run: Some(RunRef {
                                run_id: RunId("r".into()),
                                task_revision: 1,
                                launch_id: "original-launch".into(),
                            }),
                        },
                        direction: MessageDirection::Inbox,
                        kind: MessageKind::Question,
                        body: "问题🧪".repeat(100),
                    })),
                ],
            )?;
        }
        Ok(fixture)
    }
    fn commit(&self, id: &ManagerId, changes: Vec<Change>) -> TestResult {
        let saved = self.store.load(id)?;
        let source = format!("browser-fixture-{}", saved.ledger().revision());
        self.store.transact(
            id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.clone()),
                operation_id: OperationId(source),
                expected_revision: saved.ledger().revision(),
                rationale: "PRIVATE_JOURNAL_EVIDENCE".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn browser(&self) -> Result<BrowserModel, Box<dyn std::error::Error>> {
        let mut model = BrowserModel {
            registry: Some(self.store.root().into()),
            ..BrowserModel::default()
        };
        let effect = model.show();
        settle(&mut model, effect)?;
        Ok(model)
    }
    fn select(&self, model: &mut BrowserModel, index: usize) -> TestResult {
        let effect = model.action(
            model.view_generation(),
            Action::SelectManager(self.ids[index].clone()),
        );
        settle(model, effect)
    }
    fn path(&self, index: usize) -> PathBuf {
        self.store
            .root()
            .join(format!("{}.json", self.ids[index].as_str()))
    }
}
fn goal(id: &str) -> Change {
    Change::CreateGoal {
        id: GoalId(id.into()),
        objective: format!("objective {id}"),
        acceptance: "saved checks".into(),
    }
}
fn spec(objective: &str) -> TaskSpec {
    TaskSpec {
        objective: objective.into(),
        scope: "saved scope".into(),
        acceptance: "saved acceptance".into(),
    }
}
fn load(effect: Effect) -> Result<Job, Box<dyn std::error::Error>> {
    if let Effect::Load(job) = effect {
        Ok(job)
    } else {
        Err(std::io::Error::other("expected load job").into())
    }
}
fn picker(effect: Effect) -> Result<PickerToken, Box<dyn std::error::Error>> {
    if let Effect::ChooseRegistry(token) = effect {
        Ok(token)
    } else {
        Err(std::io::Error::other("expected registry picker").into())
    }
}
fn settle(model: &mut BrowserModel, mut effect: Effect) -> TestResult {
    for _ in 0..3 {
        match effect {
            Effect::None => return Ok(()),
            Effect::Load(job) => effect = model.apply(job.run()),
            Effect::ChooseRegistry(_) => {
                return Err(std::io::Error::other("unexpected picker").into());
            }
        }
    }
    Err(std::io::Error::other("browser exceeded bounded worker chain").into())
}
fn navigate(model: &mut BrowserModel, route: Route) -> TestResult {
    let effect = model.action(model.view_generation(), Action::Navigate(route));
    settle(model, effect)
}

#[test]
fn manager_browser_default_is_closed_and_explicit_read_does_not_create_missing_registry()
-> TestResult {
    let mut model = BrowserModel::default();
    assert!(!model.is_open());
    assert!(model.registry.is_none());
    assert!(model.running.is_none());
    assert!(matches!(model.action(0, Action::Refresh), Effect::None));
    let dir = tempfile::tempdir()?;
    let missing = dir.path().join("not-created");
    model.registry = Some(missing.clone());
    let effect = model.show();
    settle(&mut model, effect)?;
    assert_eq!(model.panel().error, Some(PanelError::Unavailable));
    assert!(!missing.exists());
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[test]
fn manager_browser_manager_switch_discards_late_result_and_coalesces_latest_route() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    let old_generation = model.view_generation();
    let first = load(model.action(old_generation, Action::SelectManager(f.ids[0].clone())))?;
    assert!(matches!(
        model.action(old_generation, Action::Navigate(Route::Goals)),
        Effect::None
    ));
    assert!(matches!(
        model.action(
            model.view_generation(),
            Action::SelectManager(f.ids[1].clone())
        ),
        Effect::None
    ));
    assert!(matches!(
        model.action(
            model.view_generation(),
            Action::Navigate(Route::Tasks { goal_id: None })
        ),
        Effect::None
    ));
    let latest = load(model.apply(first.run()))?;
    assert!(model.panel().cards.is_empty());
    assert_eq!(latest.token.manager, Some(f.ids[1].clone()));
    assert!(matches!(
        latest.token.kind,
        RequestKind::Query(ReadQuery::Tasks { .. })
    ));
    settle(&mut model, Effect::Load(latest))?;
    assert_eq!(model.panel().selected_manager_id, Some(f.ids[1].clone()));
    assert_eq!(model.panel().cards.len(), 1);
    assert!(model.running.is_none());
    assert!(model.desired.is_none());
    Ok(())
}

#[test]
fn manager_browser_full_token_mismatch_cannot_apply_or_release_running_worker() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    let job = load(model.action(
        model.view_generation(),
        Action::SelectManager(f.ids[0].clone()),
    ))?;
    let token = job.token();
    let mut wrong = token.clone();
    wrong.registry = Some(f.dir.path().join("other"));
    assert!(matches!(
        model.apply(Completion::worker_failed(wrong)),
        Effect::None
    ));
    assert_eq!(model.running, Some(token.clone()));
    let mut wrong = token.clone();
    wrong.kind = RequestKind::Query(ReadQuery::Goals {
        page: IdPage::default(),
    });
    model.apply(Completion::worker_failed(wrong));
    assert_eq!(model.running, Some(token));
    settle(&mut model, Effect::Load(job))?;
    assert_eq!(model.panel().error, None);
    Ok(())
}

#[test]
fn manager_browser_hide_show_and_distinct_windows_never_reuse_tokens() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    let job = load(model.action(
        model.view_generation(),
        Action::SelectManager(f.ids[0].clone()),
    ))?;
    let old_generation = model.view_generation();
    model.hide();
    assert!(!model.accepts_view(old_generation));
    assert!(matches!(model.show(), Effect::None));
    assert!(model.view_generation() > old_generation);
    let resumed = load(model.apply(job.run()))?;
    let mut other = f.browser()?;
    assert!(matches!(
        other.apply(Completion::worker_failed(resumed.token())),
        Effect::None
    ));
    assert!(other.panel().snapshot.is_none());
    settle(&mut model, Effect::Load(resumed))?;
    assert!(model.panel().snapshot.is_some());
    Ok(())
}

#[test]
fn manager_browser_picker_completion_is_revoked_by_navigation_and_new_picker() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    f.select(&mut model, 0)?;
    let original = model.registry.clone();
    let old = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    navigate(&mut model, Route::Goals)?;
    assert!(matches!(
        model.picker_finished(&old, Some(f.dir.path().into())),
        Effect::None
    ));
    assert_eq!(model.registry, original);
    let old = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let new = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    assert!(matches!(
        model.picker_finished(&old, Some(f.dir.path().into())),
        Effect::None
    ));
    let effect = model.picker_finished(&new, None);
    settle(&mut model, effect)?;
    assert_eq!(model.registry, original);
    assert!(model.panel().error.is_none());
    Ok(())
}

#[test]
fn manager_browser_picker_scope_change_waits_for_old_worker_and_cannot_show_old_name() -> TestResult
{
    let first = Fixture::new()?;
    let second = Fixture::new()?;
    let mut model = first.browser()?;
    let old = load(model.action(
        model.view_generation(),
        Action::SelectManager(first.ids[0].clone()),
    ))?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    assert!(matches!(
        model.picker_finished(&token, Some(second.store.root().into())),
        Effect::None
    ));
    assert!(model.panel().directory_open.is_loading());
    assert!(
        !ui::enabled_actions(model.panel())
            .iter()
            .any(|action| matches!(action, Action::SelectManager(_)))
    );
    let effect = model.apply(old.run());
    settle(&mut model, effect)?;
    assert_eq!(model.registry, Some(fs::canonicalize(second.store.root())?));
    assert!(model.panel().selected_manager_id.is_none());
    assert!(
        model
            .panel()
            .managers
            .iter()
            .all(|m| second.ids.contains(&m.id) && m.name.contains("verified Manager"))
    );
    Ok(())
}

#[test]
fn manager_browser_pagination_stale_revision_clears_page_then_refresh_restarts() -> TestResult {
    let f = Fixture::new()?;
    f.commit(
        &f.ids[0],
        (1..34).map(|n| goal(&format!("g{n:02}"))).collect(),
    )?;
    let mut model = f.browser()?;
    f.select(&mut model, 0)?;
    navigate(&mut model, Route::Goals)?;
    assert_eq!(model.panel().cards.len(), 32);
    assert!(model.panel().can_next);
    let revision = model
        .panel()
        .snapshot
        .ok_or("missing snapshot")?
        .ledger_revision;
    f.commit(&f.ids[0], vec![goal("g99")])?;
    let job = load(model.action(model.view_generation(), Action::Next))?;
    let RequestKind::Query(ReadQuery::Goals { page }) = &job.token.kind else {
        return Err("wrong page query".into());
    };
    assert_eq!(page.expected_ledger_revision, Some(revision));
    assert_eq!(page.after_id.as_deref(), Some("g31"));
    settle(&mut model, Effect::Load(job))?;
    assert_eq!(model.panel().error, Some(PanelError::StaleRevision));
    assert!(model.panel().cards.is_empty());
    assert!(model.panel().snapshot.is_none());
    assert!(!model.panel().can_next);
    assert!(model.position.cursor.is_none());
    let effect = model.action(model.view_generation(), Action::Refresh);
    settle(&mut model, effect)?;
    assert_eq!(model.panel().cards.len(), 32);
    assert!(
        model
            .panel()
            .snapshot
            .ok_or("missing refreshed snapshot")?
            .ledger_revision
            > revision
    );
    let effect = model.action(model.view_generation(), Action::Next);
    settle(&mut model, effect)?;
    assert_eq!(model.panel().cards.len(), 3);
    assert!(!model.panel().can_next);
    Ok(())
}

#[test]
fn manager_browser_registry_limits_and_corrupt_selected_record_fail_explicitly() -> TestResult {
    let f = Fixture::new()?;
    fs::write(f.path(0), "{broken journal}")?;
    let mut model = f.browser()?;
    assert_eq!(model.panel().managers.len(), 2);
    assert!(model.panel().snapshot.is_none());
    f.select(&mut model, 0)?;
    assert!(model.panel().error.is_some());
    assert!(model.panel().cards.is_empty());
    let dir = tempfile::tempdir()?;
    for n in 0..=MAX_REGISTRY_MANAGERS {
        fs::write(
            dir.path().join(format!("manager-{n}.json")),
            "ignored until selected",
        )?;
    }
    assert!(matches!(
        read_registry(dir.path()),
        Err(PanelError::TooLarge)
    ));
    let entries = tempfile::tempdir()?;
    for n in 0..=MAX_REGISTRY_ENTRIES {
        fs::write(entries.path().join(format!("entry-{n}.lock")), [])?;
    }
    assert!(matches!(
        read_registry(entries.path()),
        Err(PanelError::TooLarge)
    ));
    let invalid = tempfile::tempdir()?;
    fs::create_dir(invalid.path().join("manager.json"))?;
    assert!(matches!(
        read_registry(invalid.path()),
        Err(PanelError::InvalidData)
    ));
    assert!(matches!(
        read_registry(Path::new("relative")),
        Err(PanelError::InvalidData)
    ));
    Ok(())
}

#[test]
fn manager_browser_all_saved_routes_preserve_original_revision_text_and_do_not_process()
-> TestResult {
    let f = Fixture::new()?;
    f.commit(
        &f.ids[0],
        vec![Change::ReviseTask {
            id: TaskId("t".into()),
            spec: spec("new task objective"),
        }],
    )?;
    let bytes = fs::read(f.path(0))?;
    let modified = fs::metadata(f.path(0))?.modified()?;
    let entries = fs::read_dir(f.store.root())?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut model = f.browser()?;
    f.select(&mut model, 0)?;
    assert!(
        model
            .panel()
            .managers
            .iter()
            .any(|m| m.name == "First verified Manager")
    );
    let routes = [
        Route::Goals,
        Route::Goal(GoalId("g00".into())),
        Route::Tasks {
            goal_id: Some(GoalId("g00".into())),
        },
        Route::Task {
            task_id: TaskId("t".into()),
            spec_revision: Some(1),
        },
        Route::Runs(TaskId("t".into())),
        Route::Run(RunId("r".into())),
        Route::Messages {
            task_id: Some(TaskId("t".into())),
            run_id: Some(RunId("r".into())),
            filter: MessageFilter::PendingInbox,
        },
        Route::Message(MessageId("m".into())),
    ];
    for route in routes {
        navigate(&mut model, route.clone())?;
        assert_eq!(model.panel().error, None, "route {route:?}");
        assert!(model.panel().snapshot.is_some());
        assert!(!format!("{:?}", model.panel()).contains("PRIVATE_JOURNAL_EVIDENCE"));
        match route {
            Route::Run(_) => {
                assert!(
                    model
                        .panel()
                        .detail
                        .iter()
                        .any(|s| s.title == DetailTitle::Input
                            && s.body == "  原始 input\r\n\tend\n")
                );
                assert!(model.panel().cards.iter().any(|c| c.route
                    == Route::Task {
                        task_id: TaskId("t".into()),
                        spec_revision: Some(1)
                    }));
            }
            Route::Task { .. } => {
                assert!(
                    model.panel().detail.iter().any(
                        |s| s.title == DetailTitle::Objective && s.body == "original objective"
                    )
                );
            }
            Route::Messages { .. } => assert!(model.panel().cards[0].title.ends_with('…')),
            Route::Message(_) => assert!(
                model
                    .panel()
                    .detail
                    .iter()
                    .any(|s| s.title == DetailTitle::Message && s.body == "问题🧪".repeat(100))
            ),
            _ => {}
        }
    }
    assert_eq!(fs::read(f.path(0))?, bytes);
    assert_eq!(fs::metadata(f.path(0))?.modified()?, modified);
    assert_eq!(
        fs::read_dir(f.store.root())?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<Vec<_>, _>>()?,
        entries
    );
    let saved = f.store.load(&f.ids[0])?;
    assert_eq!(
        saved.ledger().messages().messages()[&MessageId("m".into())].processing,
        MessageProcessing::Pending
    );
    assert!(
        saved.ledger().runs()[&RunId("r".into())]
            .stopped_evidence
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_browser_query_mapping_preserves_filter_scope_revision_and_cursor() {
    for (filter, expected) in [
        (MessageFilter::All, ReadFilter::All),
        (MessageFilter::PendingInbox, ReadFilter::PendingInbox),
        (
            MessageFilter::UnreceivedOutbox,
            ReadFilter::UnreceivedOutbox,
        ),
        (
            MessageFilter::ReceivedOutboxPendingProcessing,
            ReadFilter::ReceivedOutboxPendingProcessing,
        ),
    ] {
        let query = query_for(&Position {
            route: Route::Messages {
                task_id: Some(TaskId("t".into())),
                run_id: Some(RunId("r".into())),
                filter,
            },
            cursor: Some(ReadCursor::Message { after_sequence: 42 }),
            revision: Some(99),
        });
        assert_eq!(
            query,
            ReadQuery::Messages {
                task_id: Some(TaskId("t".into())),
                run_id: Some(RunId("r".into())),
                filter: expected,
                page: MessagePage {
                    limit: 32,
                    after_sequence: Some(42),
                    expected_ledger_revision: Some(99)
                }
            }
        );
    }
}

#[test]
fn manager_browser_overview_lists_only_saved_project_memberships_without_catalog_probes()
-> TestResult {
    let f = Fixture::new()?;
    let catalog = parse_catalog(
        "version=2\n[[project]]\nid='q'\nname='q'\npath='/missing-membership-display-fixture'\ntarget='local'\n",
    )?;
    let before = f.store.load(&f.ids[0])?;
    f.store.revise(
        &f.ids[0],
        before.revision(),
        &[WorkspaceChange::LinkProject {
            project_id: "q".into(),
            agent: Some(Agent::Codex),
        }],
        &catalog,
    )?;
    let saved_first = std::fs::read(f.path(0))?;
    let saved_second = std::fs::read(f.path(1))?;
    let mut model = f.browser()?;
    f.select(&mut model, 0)?;
    assert!(
        model
            .panel()
            .detail
            .iter()
            .any(|section| section.title == DetailTitle::LinkedProjects
                && section.body == "p\nq · Codex")
    );
    f.select(&mut model, 1)?;
    assert!(
        model
            .panel()
            .detail
            .iter()
            .any(|section| section.title == DetailTitle::LinkedProjects && section.body == "p")
    );
    assert_eq!(std::fs::read(f.path(0))?, saved_first);
    assert_eq!(std::fs::read(f.path(1))?, saved_second);
    Ok(())
}

#[test]
fn manager_browser_failed_worker_releases_latest_job_and_history_is_bounded() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    let job = load(model.action(
        model.view_generation(),
        Action::SelectManager(f.ids[0].clone()),
    ))?;
    for _ in 0..100 {
        assert!(matches!(
            model.action(model.view_generation(), Action::Navigate(Route::Goals)),
            Effect::None
        ));
    }
    assert_eq!(model.history.len(), MAX_HISTORY);
    let latest = load(model.apply(Completion::worker_failed(job.token())))?;
    assert!(model.panel().error.is_none());
    settle(&mut model, Effect::Load(latest))?;
    assert_eq!(model.panel().cards.len(), 1);
    let job = load(model.action(model.view_generation(), Action::Refresh))?;
    model.apply(Completion::worker_failed(job.token()));
    assert_eq!(model.panel().error, Some(PanelError::Unavailable));
    assert!(model.running.is_none());
    Ok(())
}

#[test]
fn manager_browser_missing_default_opens_creation_and_only_explicit_setup_save_creates_registry()
-> TestResult {
    use crate::manager_setup_model::{Effect as SetupEffect, SetupModel, Target};
    use muxdock_ui::manager_setup_panel::Action as SetupAction;
    let directory = tempfile::tempdir()?;
    let data = directory.path().join("data");
    fs::create_dir(&data)?;
    let registry = data.join("managers");
    let mut browser = BrowserModel::default();
    let effect = browser.show_with_default(|| Some(registry.clone()));
    settle(&mut browser, effect)?;
    assert!(!registry.exists());
    assert_eq!(fs::read_dir(&data)?.count(), 0);
    assert_eq!(browser.panel().registry_state, ui::RegistryState::Uncreated);
    assert_eq!(browser.panel().error, None);
    assert!(ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    let (prospective, manager) = browser.setup_scope().ok_or("missing setup scope")?;
    assert_eq!(prospective, fs::canonicalize(&data)?.join("managers"));
    assert!(manager.is_none());
    let mut setup = SetupModel::default();
    let SetupEffect::Load(read) = setup.open(Target {
        registry: prospective,
        catalog_path: None,
        manager: None,
    }) else {
        return Err("creation form did not read".into());
    };
    assert!(matches!(setup.apply(read.run()), SetupEffect::None));
    assert!(!registry.exists());
    let generation = setup.generation();
    setup.action(
        generation,
        SetupAction::SetName("First explicit Manager".into()),
    );
    setup.action(
        generation,
        SetupAction::SetWorkspace(directory.path().join("management").display().to_string()),
    );
    assert!(!registry.exists());
    let SetupEffect::Load(save) = setup.action(generation, SetupAction::Save) else {
        return Err("creation save unavailable".into());
    };
    assert!(!registry.exists());
    let SetupEffect::Saved {
        target, manager_id, ..
    } = setup.apply(save.run())
    else {
        return Err("Manager save failed".into());
    };
    let saved = FileManagerWorkspaces::at(&target.registry).load(&manager_id)?;
    assert!(saved.projects().is_empty());
    assert!(saved.ledger().runs().is_empty());
    assert!(saved.creation_receipt().is_some());
    assert!(registry.is_dir());
    let effect = browser.reveal_saved_manager(target.registry, manager_id.clone());
    settle(&mut browser, effect)?;
    assert_eq!(browser.panel().registry_state, ui::RegistryState::Existing);
    assert_eq!(browser.panel().selected_manager_id, Some(manager_id));
    assert!(browser.panel().snapshot.is_some());
    assert!(!browser.allow_missing_default);
    Ok(())
}

#[test]
fn manager_browser_existing_default_deleted_after_observation_does_not_become_uncreated()
-> TestResult {
    let directory = tempfile::tempdir()?;
    let registry = directory.path().join("managers");
    fs::create_dir(&registry)?;
    let mut browser = BrowserModel::default();
    let effect = browser.show_with_default(|| Some(registry.clone()));
    settle(&mut browser, effect)?;
    assert_eq!(browser.panel().registry_state, ui::RegistryState::Existing);
    assert!(!browser.allow_missing_default);
    fs::remove_dir(&registry)?;
    let effect = browser.action(browser.view_generation(), Action::Refresh);
    settle(&mut browser, effect)?;
    assert_eq!(browser.panel().error, Some(PanelError::Unavailable));
    assert!(!ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    assert!(!registry.exists());
    Ok(())
}

#[test]
fn manager_browser_stale_existing_default_read_revokes_queued_missing_admission() -> TestResult {
    let directory = tempfile::tempdir()?;
    let registry = directory.path().join("managers");
    fs::create_dir(&registry)?;
    let mut browser = BrowserModel::default();
    let old = load(browser.show_with_default(|| Some(registry.clone())))?;
    let completion = old.run();
    assert!(matches!(
        browser.action(browser.view_generation(), Action::Refresh),
        Effect::None
    ));
    fs::remove_dir(&registry)?;
    let current = load(browser.apply(completion))?;
    assert!(!current.token.allow_missing_default);
    settle(&mut browser, Effect::Load(current))?;
    assert_eq!(browser.panel().error, Some(PanelError::Unavailable));
    assert!(!ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    assert!(!registry.exists());
    Ok(())
}

#[test]
fn manager_browser_rejected_picker_never_adopts_default_creation_admission() -> TestResult {
    let directory = tempfile::tempdir()?;
    let registry = directory.path().join("managers");
    let mut browser = BrowserModel::default();
    let old = load(browser.show_with_default(|| Some(registry.clone())))?;
    let token = picker(browser.action(browser.view_generation(), Action::ChooseRegistry))?;
    assert!(!token.0.allow_missing_default);
    assert!(matches!(
        browser.picker_finished(&token, Some(registry.clone())),
        Effect::None
    ));
    let selected = load(browser.apply(old.run()))?;
    assert_eq!(selected.token.registry_origin, RegistryOrigin::Default);
    assert!(matches!(selected.token.kind, RequestKind::OpenDirectory(_)));
    assert!(!selected.token.allow_missing_default);
    settle(&mut browser, Effect::Load(selected))?;
    assert_eq!(browser.registry_origin, RegistryOrigin::Default);
    assert!(browser.panel().error.is_none());
    assert_eq!(
        browser.panel().directory_open,
        ui::DirectoryOpenState::Failed(PanelError::Unavailable)
    );
    assert!(ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    let original = fs::canonicalize(directory.path())?.join("managers");
    assert_eq!(browser.registry, Some(original.clone()));
    assert!(!registry.exists());
    let foreign = directory.path().join("foreign-missing");
    let token = picker(browser.action(browser.view_generation(), Action::ChooseRegistry))?;
    let job = load(browser.picker_finished(&token, Some(foreign.clone())))?;
    assert!(!job.token.allow_missing_default);
    settle(&mut browser, Effect::Load(job))?;
    assert_eq!(browser.registry, Some(original));
    assert!(!foreign.exists());
    Ok(())
}

#[test]
fn manager_browser_unknown_default_read_failure_cannot_later_masquerade_as_absence() -> TestResult {
    let directory = tempfile::tempdir()?;
    let registry = directory.path().join("managers");
    let mut browser = BrowserModel::default();
    let job = load(browser.show_with_default(|| Some(registry.clone())))?;
    browser.apply(Completion::worker_failed(job.token()));
    assert!(!browser.allow_missing_default);
    let effect = browser.action(browser.view_generation(), Action::Refresh);
    settle(&mut browser, effect)?;
    assert_eq!(browser.panel().error, Some(PanelError::Unavailable));
    assert!(!ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    assert!(!registry.exists());
    Ok(())
}

#[test]
fn manager_browser_default_missing_requires_verified_parent_and_existing_damage_stays_error()
-> TestResult {
    let directory = tempfile::tempdir()?;
    let missing_parent = directory.path().join("absent-parent");
    let file_parent = directory.path().join("file-parent");
    fs::write(&file_parent, b"preserve parent")?;
    let registry_file = directory.path().join("registry-file");
    fs::write(&registry_file, b"preserve registry")?;
    for registry in [
        missing_parent.join("managers"),
        file_parent.join("managers"),
        registry_file.clone(),
    ] {
        let mut browser = BrowserModel::default();
        let effect = browser.show_with_default(|| Some(registry));
        settle(&mut browser, effect)?;
        assert!(browser.panel().error.is_some());
        assert!(!ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
        assert!(!browser.allow_missing_default);
    }
    assert!(!missing_parent.exists());
    assert_eq!(fs::read(file_parent)?, b"preserve parent");
    assert_eq!(fs::read(registry_file)?, b"preserve registry");
    let f = Fixture::new()?;
    fs::write(f.path(0), b"broken saved Manager")?;
    let mut browser = BrowserModel::default();
    let effect = browser.show_with_default(|| Some(f.store.root().into()));
    settle(&mut browser, effect)?;
    assert!(!browser.allow_missing_default);
    f.select(&mut browser, 0)?;
    assert!(browser.panel().error.is_some());
    assert!(!ui::enabled_actions(browser.panel()).contains(&Action::OpenCreation));
    Ok(())
}

#[test]
fn manager_browser_opens_single_manager_directory_without_exposing_another_root() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = FileManagerWorkspaces::at(dir.path().join("index"));
    let workspace = dir.path().join("manager-home");
    let intent = muxdock_platform::manager_setup::prepare_create(
        ManagerSettings {
            name: "directory Manager".into(),
            workspace: workspace.clone(),
            agent: Agent::ClaudeCode,
        },
        vec![],
        None,
    )?;
    let created = muxdock_platform::manager_setup::create_manager_in_directory(&store, &intent)?;
    let JobData::ManagerDirectory {
        canonical_root,
        manager,
    } = read_registry(&workspace).map_err(|error| format!("read directory: {error:?}"))?
    else {
        return Err("unexpected directory result".into());
    };
    assert_eq!(canonical_root, fs::canonicalize(store.root())?);
    assert_eq!(manager.id, created.manager_id);
    assert_eq!(manager.name, "directory Manager");
    Ok(())
}

#[test]
fn manager_browser_open_empty_directory_retains_scope_for_creation() -> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    let original = model.registry.clone();
    let workspace = f.dir.path().join("new-manager");
    fs::create_dir(&workspace)?;
    fs::write(workspace.join("registry.lock"), b"")?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let effect = model.picker_finished(&token, Some(workspace.clone()));
    settle(&mut model, effect)?;
    assert_eq!(
        model.registry, original,
        "opening an empty folder must not replace the active registry"
    );
    assert!(ui::enabled_actions(model.panel()).contains(&Action::OpenCreation));
    let (registry, _) = model.setup_scope().ok_or("creation scope missing")?;
    let intent = muxdock_platform::manager_setup::prepare_create(
        ManagerSettings {
            name: "ymanager".into(),
            workspace: workspace.clone(),
            agent: Agent::Codex,
        },
        vec![],
        None,
    )?;
    muxdock_platform::manager_setup::create_manager_in_directory(
        &FileManagerWorkspaces::at(registry),
        &intent,
    )?;
    assert!(workspace.join(".muxdock/manager.json").is_file());
    Ok(())
}

#[test]
fn manager_browser_open_directory_loads_overview_without_second_click() -> TestResult {
    let f = Fixture::new()?;
    let workspace = f.dir.path().join("single-manager");
    let intent = muxdock_platform::manager_setup::prepare_create(
        ManagerSettings {
            name: "directly opened".into(),
            workspace: workspace.clone(),
            agent: Agent::Codex,
        },
        vec![],
        None,
    )?;
    let created = muxdock_platform::manager_setup::create_manager_in_directory(&f.store, &intent)?;
    let mut model = f.browser()?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let effect = model.picker_finished(&token, Some(workspace));
    settle(&mut model, effect)?;
    assert_eq!(
        model.panel().selected_manager_id.as_ref(),
        Some(&created.manager_id)
    );
    assert!(
        model.panel().snapshot.is_some(),
        "opening a Manager must also load its overview"
    );
    assert!(model.panel().error.is_none());
    assert!(ui::enabled_actions(model.panel()).contains(&Action::OpenProjectLinks));
    Ok(())
}

#[test]
fn manager_browser_invalid_directory_preserves_selected_manager_and_shows_specific_error()
-> TestResult {
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    f.select(&mut model, 0)?;
    let original = model.setup_scope();
    let empty = f.dir.path().join("empty");
    fs::create_dir(&empty)?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let job = load(model.picker_finished(&token, Some(empty)))?;
    assert!(model.panel().directory_open.is_loading());
    assert_eq!(model.setup_scope(), original);
    settle(&mut model, Effect::Load(job))?;
    assert_eq!(model.setup_scope(), original);
    assert_eq!(
        model.panel().directory_open,
        ui::DirectoryOpenState::Failed(PanelError::NotManagerDirectory)
    );
    assert!(model.panel().error.is_none());
    assert!(model.panel().snapshot.is_some());
    assert!(!model.panel().directory_open.is_loading());
    Ok(())
}

#[test]
fn manager_browser_late_directory_result_cannot_replace_newer_selection() -> TestResult {
    let f = Fixture::new()?;
    let other = Fixture::new()?;
    let mut model = f.browser()?;
    let first = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let old = load(model.picker_finished(&first, Some(other.store.root().into())))?;
    let second = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    assert!(matches!(
        model.picker_finished(&second, Some(f.store.root().into())),
        Effect::None
    ));
    let effect = model.apply(old.run());
    settle(&mut model, effect)?;
    assert_eq!(model.registry, Some(fs::canonicalize(f.store.root())?));
    assert!(
        model
            .panel()
            .managers
            .iter()
            .all(|manager| f.ids.contains(&manager.id))
    );
    Ok(())
}

#[test]
fn manager_browser_bad_directory_does_not_clear_original_data_error_or_grant_creation() -> TestResult
{
    let f = Fixture::new()?;
    let mut model = f.browser()?;
    fs::write(f.path(0), b"damaged original record")?;
    f.select(&mut model, 0)?;
    assert!(model.panel().error.is_some());
    let empty = f.dir.path().join("empty");
    fs::create_dir(&empty)?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let effect = model.picker_finished(&token, Some(empty));
    settle(&mut model, effect)?;
    assert_eq!(
        model.panel().directory_open,
        ui::DirectoryOpenState::Failed(PanelError::NotManagerDirectory)
    );
    assert!(model.panel().error.is_some());
    assert!(!ui::enabled_actions(model.panel()).contains(&Action::OpenCreation));
    Ok(())
}

#[test]
fn manager_browser_corrupt_directory_selection_never_adopts_its_registry() -> TestResult {
    let f = Fixture::new()?;
    let other = Fixture::new()?;
    let mut model = f.browser()?;
    let original = model.registry.clone();
    fs::write(other.path(0), b"corrupt selected record")?;
    let token = picker(model.action(model.view_generation(), Action::ChooseRegistry))?;
    let effect = model.picker_finished(&token, Some(other.store.root().into()));
    settle(&mut model, effect)?;
    assert_eq!(model.registry, original);
    assert_eq!(
        model.panel().directory_open,
        ui::DirectoryOpenState::Failed(PanelError::InvalidData)
    );
    assert!(model.panel().error.is_none());
    Ok(())
}
