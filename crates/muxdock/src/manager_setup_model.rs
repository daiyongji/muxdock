//! Explicit setup form state. Read workers and workspace pickers are revoked by
//! scope tokens; submitted writes retain their original frozen retry identity.
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use muxdock_core::manager_workspace::{CreationProject, ManagerId, ManagerSettings};
use muxdock_platform::manager_setup::{
    self as setup, PreparedCreateIntent, SetupError as PortError, VerifiedProjectCatalog,
};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use muxdock_ui::manager_setup_panel::{self as ui, Action, Stage};

const MAX_PROJECTS: usize = 128;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub registry: PathBuf,
    pub catalog_path: Option<PathBuf>,
    pub manager: Option<ManagerId>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Read,
    Save,
    Picker,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestToken {
    instance: u64,
    generation: u64,
    target: Target,
    operation: Operation,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerToken(RequestToken);
#[derive(Debug, Clone)]
enum Frozen {
    Create {
        target: Target,
        intent: PreparedCreateIntent,
    },
    Add {
        target: Target,
        expected_configuration_revision: u64,
        project_ids: Vec<String>,
        catalog: VerifiedProjectCatalog,
    },
}
impl Frozen {
    fn target(&self) -> &Target {
        match self {
            Self::Create { target, .. } | Self::Add { target, .. } => target,
        }
    }
}
#[derive(Debug, Clone)]
enum Work {
    Read,
    Save {
        frozen: Box<Frozen>,
        reconcile: bool,
    },
}
#[derive(Debug, Clone)]
pub struct Job {
    token: RequestToken,
    work: Work,
}
#[derive(Debug, Clone)]
struct LoadedManager {
    configuration_revision: u64,
    settings: ManagerSettings,
    projects: BTreeSet<String>,
}
#[derive(Debug, Clone)]
struct Loaded {
    catalog: Option<VerifiedProjectCatalog>,
    manager: Option<LoadedManager>,
    catalog_error: Option<ui::SetupError>,
}
#[derive(Debug, Clone)]
enum ResultData {
    Loaded(Box<Loaded>),
    Saved {
        manager_id: ManagerId,
        reconciled: bool,
    },
}
#[derive(Debug, Clone)]
pub struct Completion {
    token: RequestToken,
    result: Result<ResultData, PortError>,
}
#[derive(Debug, Clone)]
pub enum Effect {
    None,
    Load(Job),
    ChooseWorkspace(PickerToken),
    Saved {
        target: Target,
        manager_id: ManagerId,
        reconciled: bool,
    },
    Closed,
}

impl Job {
    pub fn token(&self) -> RequestToken {
        self.token.clone()
    }
    /// Synchronous bounded filesystem work, run by the application worker pool.
    pub fn run(self) -> Completion {
        let result = match &self.work {
            Work::Read => {
                read_target(&self.token.target).map(|loaded| ResultData::Loaded(Box::new(loaded)))
            }
            Work::Save { frozen, reconcile } => save_frozen(frozen, *reconcile),
        };
        Completion {
            token: self.token,
            result,
        }
    }
}
impl Completion {
    pub fn worker_failed(token: RequestToken) -> Self {
        Self {
            token,
            result: Err(PortError::Unavailable),
        }
    }
}

#[derive(Debug)]
pub struct SetupModel {
    instance: u64,
    generation: u64,
    visible: bool,
    exhausted: bool,
    target: Option<Target>,
    state: ui::State,
    catalog: Option<VerifiedProjectCatalog>,
    configuration_revision: Option<u64>,
    frozen: Option<Frozen>,
    running: Option<RequestToken>,
    expected: Option<RequestToken>,
    desired: Option<Job>,
    picker: Option<PickerToken>,
    needs_reload: bool,
}
impl Default for SetupModel {
    fn default() -> Self {
        let instance = NEXT_INSTANCE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .unwrap_or(0);
        Self {
            instance,
            generation: 0,
            visible: false,
            exhausted: instance == 0,
            target: None,
            state: ui::State::default(),
            catalog: None,
            configuration_revision: None,
            frozen: None,
            running: None,
            expected: None,
            desired: None,
            picker: None,
            needs_reload: false,
        }
    }
}
impl SetupModel {
    pub fn visible(&self) -> bool {
        self.visible
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn state(&self) -> &ui::State {
        &self.state
    }
    pub fn set_keyboard_focus(&mut self, action: Option<Action>) {
        self.state.keyboard_focus = action;
    }

    pub fn open(&mut self, target: Target) -> Effect {
        self.visible = true;
        self.invalidate();
        if let Some(frozen) = &self.frozen {
            self.target = Some(frozen.target().clone());
            self.state.registry_label = Some(frozen.target().registry.display().to_string());
            self.state.stage = if self.saving() {
                Stage::Saving
            } else {
                Stage::FailedUnknown
            };
            return Effect::None;
        }
        self.state = ui::State {
            mode: if target.manager.is_some() {
                ui::Mode::AddProjects
            } else {
                ui::Mode::Create
            },
            registry_label: Some(target.registry.display().to_string()),
            catalog_label: target
                .catalog_path
                .as_ref()
                .map(|p| p.display().to_string()),
            ..ui::State::default()
        };
        self.target = Some(target);
        self.catalog = None;
        self.configuration_revision = None;
        self.needs_reload = false;
        self.schedule_read()
    }
    pub fn hide(&mut self) -> Effect {
        self.visible = false;
        self.invalidate();
        Effect::Closed
    }
    pub fn action(&mut self, generation: u64, action: Action) -> Effect {
        if !self.visible || self.exhausted || generation != self.generation {
            return Effect::None;
        }
        if action == Action::Back {
            return self.hide();
        }
        if action == Action::RetryFrozen && self.state.stage == Stage::FailedUnknown {
            return self.retry();
        }
        if !self.state.can_edit() {
            return Effect::None;
        }
        match action {
            Action::SetName(name) if self.state.mode == ui::Mode::Create => self.state.name = name,
            Action::SetWorkspace(workspace) if self.state.mode == ui::Mode::Create => {
                self.state.workspace = workspace;
                self.picker = None;
            }
            Action::SelectAgent(agent) if self.state.mode == ui::Mode::Create => {
                self.state.preferred_agent = agent;
            }
            Action::ToggleProject(id) => {
                if let Some(project) = self
                    .state
                    .projects
                    .iter_mut()
                    .find(|project| project.id == id && !project.linked)
                {
                    project.selected = !project.selected;
                }
            }
            Action::BrowseWorkspace if self.state.mode == ui::Mode::Create => {
                self.invalidate();
                let Some(token) = self.token(Operation::Picker) else {
                    return Effect::None;
                };
                let token = PickerToken(token);
                self.picker = Some(token.clone());
                return Effect::ChooseWorkspace(token);
            }
            Action::ReloadCatalog => {
                self.invalidate();
                return self.schedule_read();
            }
            Action::Save => return self.save(),
            _ => {}
        }
        Effect::None
    }
    pub fn picker_finished(&mut self, token: &PickerToken, path: Option<PathBuf>) -> Effect {
        if !self.visible
            || self.picker.as_ref() != Some(token)
            || token.0.generation != self.generation
        {
            return Effect::None;
        }
        self.invalidate();
        if let Some(path) = path {
            if let Some(path) = path.to_str() {
                path.clone_into(&mut self.state.workspace);
            } else {
                self.state.workspace.clear();
                self.state.error = Some(ui::SetupError::InvalidInput);
            }
        }
        Effect::None
    }
    pub fn apply(&mut self, completion: Completion) -> Effect {
        if self.running.as_ref() != Some(&completion.token) {
            return Effect::None;
        }
        self.running = None;
        if completion.token.operation == Operation::Save {
            if self
                .frozen
                .as_ref()
                .is_some_and(|frozen| frozen.target() == &completion.token.target)
            {
                return self.apply_save(completion.token.target, completion.result);
            }
        } else if self.visible
            && self.expected.as_ref() == Some(&completion.token)
            && self.generation == completion.token.generation
        {
            self.expected = None;
            self.state.stage = Stage::Editing;
            match completion.result {
                Ok(ResultData::Loaded(loaded)) => self.apply_loaded(*loaded),
                Err(error) => {
                    self.state.error = Some(ui_error(error));
                    self.needs_reload = true;
                }
                Ok(ResultData::Saved { .. }) => {
                    self.state.error = Some(ui::SetupError::Unavailable);
                    self.needs_reload = true;
                }
            }
        }
        self.launch_desired()
    }
    fn invalidate(&mut self) {
        self.expected = None;
        self.desired = None;
        self.picker = None;
        self.state.keyboard_focus = None;
        if let Some(next) = self.generation.checked_add(1) {
            self.generation = next;
        } else {
            self.exhausted = true;
        }
    }
    fn saving(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|token| token.operation == Operation::Save)
    }
    fn token(&self, operation: Operation) -> Option<RequestToken> {
        if self.exhausted {
            return None;
        }
        Some(RequestToken {
            instance: self.instance,
            generation: self.generation,
            target: self.target.clone()?,
            operation,
        })
    }
    fn schedule_read(&mut self) -> Effect {
        let Some(token) = self.token(Operation::Read) else {
            return Effect::None;
        };
        self.state.stage = Stage::Loading;
        self.state.error = None;
        self.expected = Some(token.clone());
        self.desired = Some(Job {
            token,
            work: Work::Read,
        });
        self.launch_desired()
    }
    fn launch_desired(&mut self) -> Effect {
        if self.running.is_some() || !self.visible {
            return Effect::None;
        }
        let Some(job) = self.desired.take() else {
            return Effect::None;
        };
        self.running = Some(job.token.clone());
        Effect::Load(job)
    }
    fn save(&mut self) -> Effect {
        if self.needs_reload || !self.state.can_save() {
            return Effect::None;
        }
        let Some(target) = self.target.clone() else {
            return Effect::None;
        };
        let project_ids: Vec<_> = self
            .state
            .projects
            .iter()
            .filter(|project| project.selected && !project.linked)
            .map(|project| project.id.clone())
            .collect();
        let frozen = if target.manager.is_none() {
            let settings = ManagerSettings {
                name: self.state.name.clone(),
                workspace: PathBuf::from(&self.state.workspace),
                agent: self.state.preferred_agent,
            };
            let projects = project_ids
                .into_iter()
                .map(|project_id| CreationProject {
                    project_id,
                    agent: None,
                })
                .collect();
            match setup::prepare_create(settings, projects, self.catalog.as_ref()) {
                Ok(intent) => Frozen::Create { target, intent },
                Err(error) => {
                    self.state.error = Some(ui_error(error));
                    return Effect::None;
                }
            }
        } else {
            let (Some(revision), Some(catalog)) =
                (self.configuration_revision, self.catalog.clone())
            else {
                return Effect::None;
            };
            Frozen::Add {
                target,
                expected_configuration_revision: revision,
                project_ids,
                catalog,
            }
        };
        self.frozen = Some(frozen);
        self.start_save(false)
    }
    fn retry(&mut self) -> Effect {
        if self.frozen.is_none() || self.running.is_some() {
            return Effect::None;
        }
        self.start_save(true)
    }
    fn start_save(&mut self, reconcile: bool) -> Effect {
        self.invalidate();
        let (Some(token), Some(frozen)) = (self.token(Operation::Save), self.frozen.clone()) else {
            return Effect::None;
        };
        self.state.stage = Stage::Saving;
        self.state.error = None;
        self.expected = Some(token.clone());
        self.desired = Some(Job {
            token,
            work: Work::Save {
                frozen: Box::new(frozen),
                reconcile,
            },
        });
        self.launch_desired()
    }
    fn apply_save(&mut self, target: Target, result: Result<ResultData, PortError>) -> Effect {
        self.expected = None;
        match result {
            Ok(ResultData::Saved {
                manager_id,
                reconciled,
            }) => {
                self.frozen = None;
                self.state.stage = Stage::Editing;
                self.state.error = None;
                self.needs_reload = true;
                Effect::Saved {
                    target,
                    manager_id,
                    reconciled,
                }
            }
            Err(error @ (PortError::Unavailable | PortError::Busy)) => {
                self.state.stage = Stage::FailedUnknown;
                self.state.error = Some(ui_error(error));
                Effect::None
            }
            Err(error) => {
                self.frozen = None;
                self.state.stage = Stage::Editing;
                let error = ui_error(error);
                self.needs_reload = matches!(
                    error,
                    ui::SetupError::Conflict
                        | ui::SetupError::TooLarge
                        | ui::SetupError::UnreadyCatalog
                );
                self.state.error = Some(error);
                Effect::None
            }
            Ok(ResultData::Loaded(_)) => {
                self.state.stage = Stage::FailedUnknown;
                self.state.error = Some(ui::SetupError::Unavailable);
                Effect::None
            }
        }
    }
    fn apply_loaded(&mut self, loaded: Loaded) {
        let selected: Vec<_> = self
            .state
            .projects
            .iter()
            .filter(|project| project.selected && !project.linked)
            .cloned()
            .collect();
        let linked = loaded.manager.as_ref().map(|manager| &manager.projects);
        let mut projects = loaded.catalog.as_ref().map_or_else(Vec::new, |catalog| {
            catalog
                .catalog()
                .projects
                .iter()
                .map(|project| {
                    let is_linked = linked.is_some_and(|linked| linked.contains(&project.id));
                    ui::ProjectOption {
                        id: project.id.clone(),
                        name: project.name.clone(),
                        location: project.path.clone(),
                        linked: is_linked,
                        selected: is_linked
                            || selected.iter().any(|choice| choice.id == project.id),
                    }
                })
                .collect()
        });
        let mut missing = false;
        for mut choice in selected.clone() {
            if !projects.iter().any(|project| project.id == choice.id) {
                choice.linked = linked.is_some_and(|linked| linked.contains(&choice.id));
                missing |= !choice.linked;
                projects.push(choice);
            }
        }
        include_saved_links(&mut projects, linked);
        if let Some(manager) = loaded.manager {
            self.configuration_revision = Some(manager.configuration_revision);
            self.state.name = manager.settings.name;
            self.state.workspace = manager.settings.workspace.display().to_string();
            self.state.preferred_agent = manager.settings.agent;
        }
        let too_large = projects.len() > MAX_PROJECTS;
        if too_large {
            projects.retain(|project| {
                project.linked || selected.iter().any(|choice| choice.id == project.id)
            });
            projects.sort_by_key(|project| !selected.iter().any(|choice| choice.id == project.id));
            projects.truncate(MAX_PROJECTS);
        }
        self.catalog = if too_large { None } else { loaded.catalog };
        self.state.catalog_ready = self.catalog.is_some() && !missing;
        self.state.projects = projects;
        self.state.error = if too_large || loaded.catalog_error == Some(ui::SetupError::TooLarge) {
            Some(ui::SetupError::TooLarge)
        } else if missing {
            Some(ui::SetupError::Conflict)
        } else {
            loaded.catalog_error
        };
        self.needs_reload = missing || self.state.error == Some(ui::SetupError::TooLarge);
    }
}

fn include_saved_links(projects: &mut Vec<ui::ProjectOption>, linked: Option<&BTreeSet<String>>) {
    if let Some(linked) = linked {
        for id in linked {
            if projects.len() > MAX_PROJECTS {
                break;
            }
            if !projects.iter().any(|project| &project.id == id) {
                projects.push(ui::ProjectOption {
                    id: id.clone(),
                    name: id.clone(),
                    location: String::new(),
                    linked: true,
                    selected: true,
                });
            }
        }
    }
}

fn read_target(target: &Target) -> Result<Loaded, PortError> {
    if !target.registry.is_absolute() {
        return Err(PortError::InvalidInput);
    }
    let manager = target
        .manager
        .as_ref()
        .map(|id| {
            FileManagerWorkspaces::at(&target.registry)
                .load(id)
                .map(|manager| LoadedManager {
                    configuration_revision: manager.revision(),
                    settings: manager.settings().clone(),
                    projects: manager.projects().keys().cloned().collect(),
                })
                .map_err(|_| PortError::Unavailable)
        })
        .transpose()?;
    let (catalog, catalog_error) =
        target
            .catalog_path
            .as_ref()
            .map_or((None, Some(ui::SetupError::UnreadyCatalog)), |path| {
                match VerifiedProjectCatalog::load(path) {
                    Ok(catalog) if catalog.catalog().projects.len() <= MAX_PROJECTS => {
                        (Some(catalog), None)
                    }
                    Ok(_) | Err(PortError::TooLarge) => (None, Some(ui::SetupError::TooLarge)),
                    Err(error) => (None, Some(ui_error(error))),
                }
            });
    Ok(Loaded {
        catalog,
        manager,
        catalog_error,
    })
}
fn save_frozen(frozen: &Frozen, reconcile: bool) -> Result<ResultData, PortError> {
    let store = FileManagerWorkspaces::at(&frozen.target().registry);
    match frozen {
        Frozen::Create { intent, .. } => {
            setup::create_manager_in_directory(&store, intent).map(|outcome| ResultData::Saved {
                manager_id: outcome.manager_id,
                reconciled: false,
            })
        }
        Frozen::Add {
            target,
            expected_configuration_revision,
            project_ids,
            catalog,
        } => {
            let id = target.manager.as_ref().ok_or(PortError::InvalidInput)?;
            if reconcile {
                let current = store.load(id).map_err(|_| PortError::Unavailable)?;
                if project_ids
                    .iter()
                    .all(|project| current.projects().contains_key(project))
                {
                    return Ok(ResultData::Saved {
                        manager_id: id.clone(),
                        reconciled: true,
                    });
                }
                if current.revision() != *expected_configuration_revision {
                    return Err(PortError::StaleConfiguration);
                }
            }
            setup::add_projects(
                &store,
                id,
                *expected_configuration_revision,
                project_ids,
                catalog,
            )
            .map(|saved| ResultData::Saved {
                manager_id: saved.id().clone(),
                reconciled: false,
            })
        }
    }
}
fn ui_error(error: PortError) -> ui::SetupError {
    match error {
        PortError::CatalogUnavailable | PortError::CatalogNotV2 => ui::SetupError::UnreadyCatalog,
        PortError::InvalidInput => ui::SetupError::InvalidInput,
        PortError::DirectoryOverlapsStorage => ui::SetupError::DirectoryOverlapsStorage,
        PortError::CatalogChanged
        | PortError::MissingProject
        | PortError::WorkspaceInUse
        | PortError::RequestConflict
        | PortError::StaleConfiguration => ui::SetupError::Conflict,
        PortError::Busy => ui::SetupError::Busy,
        PortError::TooLarge => ui::SetupError::TooLarge,
        PortError::Unavailable => ui::SetupError::Unavailable,
    }
}

#[cfg(test)]
#[path = "manager_setup_model_tests.rs"]
mod tests;
