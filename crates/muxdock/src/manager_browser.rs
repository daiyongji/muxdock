//! Per-window, opt-in read-only Manager browser. Tokens revoke stale view actions,
//! workers and registry pickers. At most one worker runs and one latest job waits.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use muxdock_core::manager_workspace::ManagerId;
use muxdock_platform::manager_local_directory::VerifiedLocalDirectory;
use muxdock_platform::manager_read::{
    IdPage, ManagerReader, MessageFilter as ReadFilter, MessagePage, ReadCursor, ReadError,
    ReadQuery, ReadView,
};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use muxdock_ui::manager_panel::{self as ui, Action, PanelError, PanelState, Route};

#[path = "manager_browser_projection.rs"]
mod projection;

pub const MAX_REGISTRY_ENTRIES: usize = 128;
pub const MAX_REGISTRY_MANAGERS: usize = 32;
const MAX_HISTORY: usize = 32;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RegistryOrigin {
    #[default]
    Unselected,
    Default,
    Selected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Position {
    route: Route,
    cursor: Option<ReadCursor>,
    revision: Option<u64>,
}
impl Default for Position {
    fn default() -> Self {
        Self {
            route: Route::Overview,
            cursor: None,
            revision: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum RequestKind {
    Registry,
    OpenDirectory(PathBuf),
    Query(ReadQuery),
    Picker,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestToken {
    instance: u64,
    generation: u64,
    registry: Option<PathBuf>,
    registry_origin: RegistryOrigin,
    allow_missing_default: bool,
    manager: Option<ManagerId>,
    position: Position,
    kind: RequestKind,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerToken(RequestToken);
#[derive(Debug, Clone)]
pub struct Job {
    token: RequestToken,
}
#[derive(Debug, Clone)]
enum JobData {
    ManagerDirectory {
        canonical_root: PathBuf,
        manager: ui::ManagerOption,
    },
    Registry {
        canonical_root: PathBuf,
        managers: Vec<ui::ManagerOption>,
    },
    UncreatedRegistry {
        prospective_root: PathBuf,
    },
    View(ReadView),
}
#[derive(Debug, Clone)]
pub struct Completion {
    token: RequestToken,
    result: Result<JobData, PanelError>,
}
#[derive(Debug, Clone)]
pub enum Effect {
    None,
    Load(Job),
    ChooseRegistry(PickerToken),
}

impl Job {
    pub fn token(&self) -> RequestToken {
        self.token.clone()
    }
    /// Pure synchronous worker; the application calls this in spawn_blocking.
    pub fn run(self) -> Completion {
        let result = match &self.token.kind {
            RequestKind::Registry => self
                .token
                .registry
                .as_deref()
                .ok_or(PanelError::Unavailable)
                .and_then(|path| read_registry_job(path, self.token.allow_missing_default)),
            RequestKind::OpenDirectory(path) => read_directory_selection(path),
            RequestKind::Query(query) => match (&self.token.registry, &self.token.manager) {
                (Some(root), Some(manager)) => {
                    ManagerReader::new(FileManagerWorkspaces::at(root), manager.clone())
                        .read(query.clone())
                        .map(JobData::View)
                        .map_err(read_error)
                }
                _ => Err(PanelError::InvalidData),
            },
            RequestKind::Picker => Err(PanelError::InvalidData),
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
            result: Err(PanelError::Unavailable),
        }
    }
}

#[derive(Debug)]
pub struct BrowserModel {
    instance: u64,
    generation: u64,
    open: bool,
    exhausted: bool,
    registry: Option<PathBuf>,
    registry_origin: RegistryOrigin,
    allow_missing_default: bool,
    manager: Option<ManagerId>,
    position: Position,
    history: Vec<Position>,
    panel: PanelState,
    next_cursor: Option<ReadCursor>,
    expected: Option<RequestToken>,
    running: Option<RequestToken>,
    desired: Option<Job>,
    picker: Option<PickerToken>,
}
impl Default for BrowserModel {
    fn default() -> Self {
        let instance = NEXT_INSTANCE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .unwrap_or(0);
        Self {
            instance,
            generation: 0,
            open: false,
            exhausted: instance == 0,
            registry: None,
            registry_origin: RegistryOrigin::Unselected,
            allow_missing_default: false,
            manager: None,
            position: Position::default(),
            history: Vec::new(),
            panel: PanelState::default(),
            next_cursor: None,
            expected: None,
            running: None,
            desired: None,
            picker: None,
        }
    }
}
impl BrowserModel {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn view_generation(&self) -> u64 {
        self.generation
    }
    pub fn accepts_view(&self, generation: u64) -> bool {
        self.open && !self.exhausted && generation == self.generation
    }
    pub fn panel(&self) -> &PanelState {
        &self.panel
    }
    pub fn setup_scope(&self) -> Option<(PathBuf, Option<ManagerId>)> {
        Some((self.registry.clone()?, self.manager.clone()))
    }
    pub fn suspend_for_setup(&mut self) {
        self.invalidate();
    }
    pub fn reveal_saved_manager(&mut self, registry: PathBuf, manager: ManagerId) -> Effect {
        self.invalidate();
        let registry_label = registry.display().to_string();
        self.registry = Some(registry);
        self.registry_origin = RegistryOrigin::Selected;
        self.allow_missing_default = false;
        self.panel.registry_state = ui::RegistryState::Existing;
        self.manager = Some(manager.clone());
        self.position = Position::default();
        self.history.clear();
        self.panel.registry_label = Some(registry_label);
        self.panel.managers.clear();
        self.panel.managers.push(ui::ManagerOption {
            name: manager.as_str().into(),
            id: manager.clone(),
        });
        self.panel.selected_manager_id = Some(manager);
        self.schedule_current()
    }
    pub fn set_keyboard_focus(&mut self, action: Option<Action>) {
        self.panel.keyboard_focus = action;
    }

    pub fn show(&mut self) -> Effect {
        self.show_with_default(|| {
            FileManagerWorkspaces::in_app_data().map(|store| store.root().to_path_buf())
        })
    }
    fn show_with_default(&mut self, default_registry: impl FnOnce() -> Option<PathBuf>) -> Effect {
        if self.open {
            return Effect::None;
        }
        self.open = true;
        self.invalidate();
        if self.registry.is_none() {
            self.registry = default_registry();
            self.registry_origin = RegistryOrigin::Default;
            self.allow_missing_default = true;
            self.panel.registry_label = self
                .registry
                .as_ref()
                .map(|path| path.display().to_string());
        }
        self.schedule_current()
    }
    /// Hiding revokes permission to apply pending results, not the running disk
    /// read itself. Generation and worker slot survive until that read finishes.
    pub fn hide(&mut self) {
        self.open = false;
        self.invalidate();
    }

    pub fn action(&mut self, generation: u64, action: Action) -> Effect {
        if !self.accepts_view(generation) {
            return Effect::None;
        }
        self.panel.directory_open = ui::DirectoryOpenState::Idle;
        match action {
            Action::OpenCreation | Action::OpenProjectLinks => Effect::None,
            Action::ChooseRegistry => {
                self.invalidate();
                let token = PickerToken(self.token(RequestKind::Picker));
                self.picker = Some(token.clone());
                Effect::ChooseRegistry(token)
            }
            Action::SelectManager(manager) => {
                if !self.panel.managers.iter().any(|item| item.id == manager) {
                    return Effect::None;
                }
                self.invalidate();
                self.manager = Some(manager.clone());
                self.panel.selected_manager_id = Some(manager);
                self.position = Position::default();
                self.history.clear();
                self.schedule_current()
            }
            Action::Navigate(route) => {
                if self.manager.is_none() {
                    return Effect::None;
                }
                self.invalidate();
                self.push_history();
                self.position = Position {
                    route,
                    cursor: None,
                    revision: None,
                };
                self.schedule_current()
            }
            Action::Back => {
                let Some(previous) = self.history.pop() else {
                    return Effect::None;
                };
                self.invalidate();
                self.position = previous;
                self.schedule_current()
            }
            Action::Refresh => {
                self.invalidate();
                self.position.cursor = None;
                self.position.revision = None;
                self.schedule_current()
            }
            Action::Next => self.next_page(),
        }
    }

    pub fn picker_finished(&mut self, token: &PickerToken, path: Option<PathBuf>) -> Effect {
        if !self.open
            || self.picker.as_ref() != Some(token)
            || token.0.generation != self.generation
        {
            return Effect::None;
        }
        self.invalidate();
        if let Some(path) = path {
            // The chosen folder is a candidate until a bounded read validates
            // it. Never make an empty/arbitrary folder the creation registry.
            let job = Job {
                token: self.token(RequestKind::OpenDirectory(path)),
            };
            self.expected = Some(job.token.clone());
            self.desired = Some(job);
            self.panel.directory_open = ui::DirectoryOpenState::Loading;
            self.panel.loading = true;
            return self.launch_desired();
        }
        self.schedule_current()
    }

    pub fn apply(&mut self, completion: Completion) -> Effect {
        if self.running.as_ref() != Some(&completion.token) {
            return Effect::None;
        }
        self.running = None;
        self.observe_default_registry(&completion);
        if self.open
            && self.expected.as_ref() == Some(&completion.token)
            && completion.token.generation == self.generation
            && completion.token.instance == self.instance
        {
            self.expected = None;
            self.panel.loading = false;
            if matches!(completion.token.kind, RequestKind::OpenDirectory(_)) {
                return self.apply_directory_result(completion.result);
            }
            return self.apply_current(completion.result);
        }
        self.launch_desired()
    }

    fn observe_default_registry(&mut self, completion: &Completion) {
        if self.registry_origin != RegistryOrigin::Default
            || completion.token.registry_origin != RegistryOrigin::Default
            || completion.token.kind != RequestKind::Registry
            || matches!(completion.result, Ok(JobData::UncreatedRegistry { .. }))
        {
            return;
        }
        // A stale read may still establish that this one default scope existed
        // or could not be verified. It may revoke first-creation admission only;
        // it cannot apply content or grant admission to another scope.
        self.allow_missing_default = false;
        if let Some(job) = &mut self.desired
            && job.token.registry_origin == RegistryOrigin::Default
            && job.token.allow_missing_default
        {
            job.token.allow_missing_default = false;
            self.expected = Some(job.token.clone());
        }
    }

    fn invalidate(&mut self) {
        self.expected = None;
        self.desired = None;
        self.picker = None;
        self.panel.loading = false;
        if self.panel.directory_open.is_loading() {
            self.panel.directory_open = ui::DirectoryOpenState::Idle;
        }
        self.panel.keyboard_focus = None;
        if let Some(next) = self.generation.checked_add(1) {
            self.generation = next;
        } else {
            self.exhausted = true;
        }
    }
    fn token(&self, kind: RequestKind) -> RequestToken {
        RequestToken {
            instance: self.instance,
            generation: self.generation,
            registry: self.registry.clone(),
            registry_origin: self.registry_origin,
            allow_missing_default: self.registry_origin == RegistryOrigin::Default
                && self.allow_missing_default
                && kind == RequestKind::Registry,
            manager: self.manager.clone(),
            position: self.position.clone(),
            kind,
        }
    }
    fn schedule_current(&mut self) -> Effect {
        self.clear_view();
        if !self.open || self.exhausted {
            return Effect::None;
        }
        if self.registry.is_none() {
            self.panel.error = Some(PanelError::Unavailable);
            return Effect::None;
        }
        let kind = if self.manager.is_some() {
            RequestKind::Query(query_for(&self.position))
        } else {
            RequestKind::Registry
        };
        let job = Job {
            token: self.token(kind),
        };
        self.expected = Some(job.token.clone());
        self.desired = Some(job);
        self.panel.loading = true;
        self.launch_desired()
    }
    fn launch_desired(&mut self) -> Effect {
        if self.running.is_some() || !self.open {
            return Effect::None;
        }
        let Some(job) = self.desired.take() else {
            return Effect::None;
        };
        self.running = Some(job.token.clone());
        Effect::Load(job)
    }
    fn clear_view(&mut self) {
        self.panel.error = None;
        self.panel.cards.clear();
        self.panel.detail.clear();
        self.panel.snapshot = None;
        self.panel.can_next = false;
        self.panel.can_back = !self.history.is_empty();
        self.panel.route_label = projection::route_label(&self.position.route);
        self.next_cursor = None;
    }
    fn push_history(&mut self) {
        if self.history.len() == MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(self.position.clone());
    }
    fn next_page(&mut self) -> Effect {
        let (Some(cursor), Some(stamp)) = (&self.next_cursor, self.panel.snapshot) else {
            return Effect::None;
        };
        let cursor = cursor.clone();
        self.invalidate();
        self.push_history();
        self.position.cursor = Some(cursor);
        self.position.revision = Some(stamp.ledger_revision);
        self.schedule_current()
    }
    fn apply_directory_result(&mut self, result: Result<JobData, PanelError>) -> Effect {
        self.panel.directory_open = ui::DirectoryOpenState::Idle;
        match result {
            Ok(data) => {
                self.invalidate();
                self.registry_origin = RegistryOrigin::Selected;
                self.allow_missing_default = false;
                self.manager = None;
                self.panel.selected_manager_id = None;
                self.position = Position::default();
                self.history.clear();
                self.clear_view();
                self.apply_current(Ok(data))
            }
            Err(error) => {
                self.panel.directory_open = ui::DirectoryOpenState::Failed(error);
                // Recover the original view, including an initial read that
                // completed while the picker was open. No scope was replaced.
                self.schedule_current()
            }
        }
    }

    fn apply_current(&mut self, result: Result<JobData, PanelError>) -> Effect {
        match result {
            Ok(JobData::ManagerDirectory {
                canonical_root,
                manager,
            }) => {
                let effect = self.reveal_saved_manager(canonical_root, manager.id.clone());
                self.panel.managers = vec![manager];
                return effect;
            }
            Ok(JobData::Registry {
                canonical_root,
                managers,
            }) => {
                self.registry = Some(canonical_root.clone());
                self.allow_missing_default = false;
                self.panel.registry_state = ui::RegistryState::Existing;
                self.panel.registry_label = Some(canonical_root.display().to_string());
                self.panel.managers = managers;
            }
            Ok(JobData::UncreatedRegistry { prospective_root }) => {
                if self.registry_origin != RegistryOrigin::Default || !self.allow_missing_default {
                    self.fail(PanelError::Unavailable);
                    return Effect::None;
                }
                self.registry = Some(prospective_root.clone());
                self.panel.registry_label = Some(prospective_root.display().to_string());
                self.panel.registry_state = ui::RegistryState::Uncreated;
                self.panel.managers.clear();
            }
            Ok(JobData::View(view)) => {
                if view.view_version != muxdock_platform::manager_read::READ_VIEW_VERSION
                    || !view.snapshot_only
                {
                    self.panel.error = Some(PanelError::InvalidData);
                    return Effect::None;
                }
                if self
                    .position
                    .revision
                    .is_some_and(|expected| expected != view.ledger_revision)
                    && self.position.cursor.is_some()
                {
                    self.fail(PanelError::StaleRevision);
                    return Effect::None;
                }
                match projection::project(&self.position.route, &view.data) {
                    Ok(projected) => {
                        self.panel.cards = projected.cards;
                        self.panel.detail = projected.detail;
                        if let (Some(id), Some(name)) = (&self.manager, projected.manager_name)
                            && let Some(manager) =
                                self.panel.managers.iter_mut().find(|item| &item.id == id)
                        {
                            manager.name = name;
                        }
                        self.panel.snapshot = Some(ui::SnapshotStamp {
                            configuration_revision: view.config_revision,
                            ledger_revision: view.ledger_revision,
                        });
                        self.position.revision = Some(view.ledger_revision);
                        self.next_cursor = view.next_cursor;
                        self.panel.can_next = self.next_cursor.is_some();
                    }
                    Err(error) => self.fail(error),
                }
            }
            Err(error) => self.fail(error),
        }
        Effect::None
    }
    fn fail(&mut self, error: PanelError) {
        self.panel.cards.clear();
        self.panel.detail.clear();
        self.panel.snapshot = None;
        self.next_cursor = None;
        self.panel.can_next = false;
        self.panel.error = Some(error);
        if error == PanelError::StaleRevision {
            self.position.cursor = None;
            self.position.revision = None;
        }
    }
}

fn query_for(position: &Position) -> ReadQuery {
    let ids = IdPage {
        limit: 32,
        after_id: match &position.cursor {
            Some(ReadCursor::Id { after_id }) => Some(after_id.clone()),
            _ => None,
        },
        expected_ledger_revision: position.revision,
    };
    let messages = MessagePage {
        limit: 32,
        after_sequence: match position.cursor {
            Some(ReadCursor::Message { after_sequence }) => Some(after_sequence),
            _ => None,
        },
        expected_ledger_revision: position.revision,
    };
    match &position.route {
        Route::Overview => ReadQuery::Overview {},
        Route::Goals => ReadQuery::Goals { page: ids },
        Route::Goal(goal_id) => ReadQuery::Goal {
            goal_id: goal_id.clone(),
        },
        Route::Tasks { goal_id } => ReadQuery::Tasks {
            goal_id: goal_id.clone(),
            project_id: None,
            page: ids,
        },
        Route::Task {
            task_id,
            spec_revision,
        } => ReadQuery::Task {
            task_id: task_id.clone(),
            spec_revision: *spec_revision,
        },
        Route::Runs(task_id) => ReadQuery::Runs {
            task_id: task_id.clone(),
            page: ids,
        },
        Route::Run(run_id) => ReadQuery::Run {
            run_id: run_id.clone(),
        },
        Route::Messages {
            task_id,
            run_id,
            filter,
        } => ReadQuery::Messages {
            task_id: task_id.clone(),
            run_id: run_id.clone(),
            filter: match filter {
                ui::MessageFilter::All => ReadFilter::All,
                ui::MessageFilter::PendingInbox => ReadFilter::PendingInbox,
                ui::MessageFilter::UnreceivedOutbox => ReadFilter::UnreceivedOutbox,
                ui::MessageFilter::ReceivedOutboxPendingProcessing => {
                    ReadFilter::ReceivedOutboxPendingProcessing
                }
            },
            page: messages,
        },
        Route::Message(message_id) => ReadQuery::Message {
            message_id: message_id.clone(),
        },
    }
}

fn read_registry_job(path: &Path, allow_missing_default: bool) -> Result<JobData, PanelError> {
    if !allow_missing_default {
        return read_registry(path);
    }
    if !path.is_absolute() {
        return Err(PanelError::InvalidData);
    }
    match fs::symlink_metadata(path) {
        Ok(_) => read_registry(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(PanelError::Unavailable)?;
            let name = path.file_name().ok_or(PanelError::Unavailable)?;
            let verified =
                VerifiedLocalDirectory::capture(parent).map_err(|_| PanelError::Unavailable)?;
            let prospective_root =
                PathBuf::from(&verified.identity().canonical_at_claim).join(name);
            let result = match fs::symlink_metadata(&prospective_root) {
                Ok(_) => read_registry(&prospective_root),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(JobData::UncreatedRegistry { prospective_root })
                }
                Err(_) => Err(PanelError::Unavailable),
            };
            verified.revalidate().map_err(|_| PanelError::Unavailable)?;
            result
        }
        Err(_) => Err(PanelError::Unavailable),
    }
}

fn read_directory_selection(path: &Path) -> Result<JobData, PanelError> {
    let mut data = read_registry(path)?;
    match &mut data {
        JobData::ManagerDirectory { .. } => {}
        JobData::Registry {
            canonical_root,
            managers,
        } => {
            if managers.is_empty() {
                return Err(PanelError::NotManagerDirectory);
            }
            // Retain explicit legacy-registry compatibility, but validate its
            // records before adopting this scope. A folder name is not proof.
            let store = FileManagerWorkspaces::at(canonical_root.as_path());
            for manager in managers {
                let saved = store
                    .load(&manager.id)
                    .map_err(|_| PanelError::InvalidData)?;
                manager.name.clone_from(&saved.settings().name);
            }
        }
        _ => return Err(PanelError::InvalidData),
    }
    Ok(data)
}

fn read_registry(path: &Path) -> Result<JobData, PanelError> {
    if !path.is_absolute() {
        return Err(PanelError::InvalidData);
    }
    let canonical_root = fs::canonicalize(path).map_err(|_| PanelError::Unavailable)?;
    if !canonical_root.is_dir() {
        return Err(PanelError::Unavailable);
    }
    if let Some((store, manager)) = FileManagerWorkspaces::open_manager_directory(&canonical_root)
        .map_err(|_| PanelError::Unavailable)?
    {
        return Ok(JobData::ManagerDirectory {
            canonical_root: store.root().to_path_buf(),
            manager: ui::ManagerOption {
                id: manager.id,
                name: manager.settings.name,
            },
        });
    }
    let entries = fs::read_dir(&canonical_root).map_err(|_| PanelError::Unavailable)?;
    let mut managers = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index >= MAX_REGISTRY_ENTRIES {
            return Err(PanelError::TooLarge);
        }
        let entry = entry.map_err(|_| PanelError::Unavailable)?;
        let path = entry.path();
        if !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or(PanelError::InvalidData)?;
        let id = ManagerId::new(id.into()).map_err(|_| PanelError::InvalidData)?;
        if !entry
            .file_type()
            .map_err(|_| PanelError::Unavailable)?
            .is_file()
            || path.file_name().and_then(|s| s.to_str())
                != Some(format!("{}.json", id.as_str()).as_str())
        {
            return Err(PanelError::InvalidData);
        }
        if managers.len() == MAX_REGISTRY_MANAGERS {
            return Err(PanelError::TooLarge);
        }
        managers.push(ui::ManagerOption {
            name: id.as_str().into(),
            id,
        });
    }
    managers.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(JobData::Registry {
        canonical_root,
        managers,
    })
}
fn read_error(error: ReadError) -> PanelError {
    match error {
        ReadError::TooLarge => PanelError::TooLarge,
        ReadError::StaleRevision { .. } => PanelError::StaleRevision,
        ReadError::Unavailable => PanelError::Unavailable,
        ReadError::InvalidQuery | ReadError::NotFound => PanelError::InvalidData,
    }
}

#[cfg(test)]
#[path = "manager_browser_tests.rs"]
mod tests;
