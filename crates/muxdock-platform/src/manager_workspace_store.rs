//! Manager registry and workspace storage (ADR-0118).
//!
//! Each registered Manager is one identity-bound configuration + ledger file.
//! New creation is explicit; opening or mutating a missing file always fails.
//! Blocking filesystem work belongs on an application worker thread.

use crate::manager_directory_coordinator::CoordinatedReceiptStart;
use crate::manager_receipts::registration::CreatedReceiptCommit;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use muxdock_core::manager::{Change, DecisionReceipt, DecisionRequest};
use muxdock_core::manager_workspace::{
    ManagerId, ManagerSettings, ManagerWorkspace, WorkspaceChange,
};
use muxdock_core::project_catalog::{ProjectCatalog, generate_catalog_id};

use crate::manager_directory_coordinator::CoordinatedManagerStart;
use crate::manager_intents::OwnedLocalIntentCommit;
use crate::manager_native_manager::OwnedManagerSessionObservation;
use crate::manager_store::{ManagerStoreError, acquire_lock, write_document};

/// Lightweight list result; journal replay is validated and discarded per entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerSummary {
    pub id: ManagerId,
    pub settings: ManagerSettings,
    pub revision: u64,
    pub project_count: usize,
}

#[derive(Debug, Clone)]
pub struct FileManagerWorkspaces {
    root: PathBuf,
}

impl FileManagerWorkspaces {
    /// No I/O. Explicit roots support isolated tests and future application wiring.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Production storage is separate from management documents and project memory.
    /// This only selects a path and never initializes user data during app startup.
    #[must_use]
    pub fn in_app_data() -> Option<Self> {
        crate::paths::data_dir().map(|root| Self::at(root.join("managers")))
    }

    /// Open a known Manager by its own directory without moving or registering
    /// anything. A broken existing registration is an error, never an empty home.
    pub fn open_manager_directory(
        directory: &Path,
    ) -> Result<Option<(Self, ManagerSummary)>, ManagerStoreError> {
        use crate::manager_home::{ANCHOR_NAME, HomeAnchor, RECORD_NAME, STATE_DIRECTORY};
        if !directory.is_absolute() {
            return Err(ManagerStoreError::InvalidPath);
        }
        let directory = fs::canonicalize(directory)?;
        let state = directory.join(STATE_DIRECTORY);
        let anchor_path = state.join(ANCHOR_NAME);
        match fs::symlink_metadata(&anchor_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return match fs::symlink_metadata(state.join(RECORD_NAME)) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    _ => Err(ManagerStoreError::Format(
                        "Manager directory registration is missing".into(),
                    )),
                };
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let anchor: HomeAnchor = crate::manager_store::read_document(&anchor_path)?;
        if anchor.location.workspace != directory {
            return Err(ManagerStoreError::Format(
                "Manager directory moved or belongs to another location".into(),
            ));
        }
        let store = Self::at(&anchor.location.registry_root);
        let manager = store.load(&anchor.location.manager_id)?;
        let summary = ManagerSummary {
            id: manager.id().clone(),
            settings: manager.settings().clone(),
            revision: manager.revision(),
            project_count: manager.projects().len(),
        };
        Ok(Some((store, summary)))
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, id: &ManagerId) -> Result<PathBuf, ManagerStoreError> {
        self.check_root()?;
        Ok(self.root.join(format!("{}.json", id.as_str())))
    }

    fn check_root(&self) -> Result<(), ManagerStoreError> {
        if self.root.is_absolute() {
            Ok(())
        } else {
            Err(ManagerStoreError::InvalidPath)
        }
    }

    /// A missing registry is an empty list, never an implicit new Manager.
    /// Corrupt, incompatible or identity-mismatched entries remain visible errors.
    pub fn list(&self) -> Result<Vec<ManagerSummary>, ManagerStoreError> {
        self.check_root()?;
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut summaries = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| ManagerStoreError::Format("invalid Manager filename".into()))?;
            let id = ManagerId::new(name.to_owned())?;
            let manager = self.load(&id)?;
            summaries.push(ManagerSummary {
                id,
                settings: manager.settings().clone(),
                revision: manager.revision(),
                project_count: manager.projects().len(),
            });
        }
        summaries.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(summaries)
    }

    /// Creates a fresh identity and an empty ledger in the same atomic snapshot.
    /// Existing workspace files are preserved; only missing directories are made.
    /// The caller chooses the workspace explicitly. No rules, native configs,
    /// project briefs or sessions are created. Failed saves may leave empty dirs.
    pub fn create(
        &self,
        mut settings: ManagerSettings,
    ) -> Result<ManagerWorkspace, ManagerStoreError> {
        self.check_root()?;
        settings.validate()?;
        fs::create_dir_all(&self.root)?;
        let store = Self::at(fs::canonicalize(&self.root)?);
        // Serialize registration so cooperating creators cannot bind two Managers
        // to the same canonical management directory. This is not an execution lock.
        let lock = acquire_lock(&store.root.join("registry"))?;
        fs::create_dir_all(&settings.workspace)?;
        settings.workspace = fs::canonicalize(&settings.workspace)?;
        crate::manager_home::reject_existing_home(&settings.workspace)?;
        if store
            .list()?
            .iter()
            .any(|m| m.settings.workspace == settings.workspace)
        {
            return Err(ManagerStoreError::Format(
                "workspace already belongs to a registered Manager; open that Manager".into(),
            ));
        }
        let id = ManagerId::new(generate_catalog_id("manager"))?;
        let manager = ManagerWorkspace::new(id, settings)?;
        write_document(&store.path(manager.id())?, &manager, true)?;
        drop(lock);
        Ok(manager)
    }

    /// Strict reopen. Never substitutes a blank ledger for a lost record.
    pub fn load(&self, id: &ManagerId) -> Result<ManagerWorkspace, ManagerStoreError> {
        self.check_root()?;
        Ok(crate::manager_home::resolve(&self.root, id)?.manager)
    }

    /// Save setup using its own expected revision; concurrent ledger changes are
    /// loaded under the same lock and retained.
    pub fn revise(
        &self,
        id: &ManagerId,
        expected_revision: u64,
        changes: &[WorkspaceChange],
        catalog: &ProjectCatalog,
    ) -> Result<ManagerWorkspace, ManagerStoreError> {
        self.edit(id, |manager| {
            manager.revise(expected_revision, changes, catalog)?;
            Ok(manager.clone())
        })
    }

    /// Returns a decision receipt only after saving the identity-bound snapshot.
    /// Membership is checked by core; actual dispatch remains separately gated.
    pub fn transact(
        &self,
        id: &ManagerId,
        expected_revision: u64,
        request: DecisionRequest,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        self.edit(id, |manager| {
            reject_host_only_events(manager, &request)?;
            Ok(manager.transact(expected_revision, request)?)
        })
    }

    fn edit<T>(
        &self,
        id: &ManagerId,
        change: impl FnOnce(&mut ManagerWorkspace) -> Result<T, ManagerStoreError>,
    ) -> Result<T, ManagerStoreError> {
        self.locked(id)?.edit(change)
    }

    /// Resolve and strictly read the existing authoritative record without
    /// acquiring or creating a lock. Callers pin this path before later writes.
    pub(crate) fn read_record_path(&self, id: &ManagerId) -> Result<PathBuf, ManagerStoreError> {
        self.check_root()?;
        Ok(crate::manager_home::resolve(&self.root, id)?.path)
    }

    pub(crate) fn locked(
        &self,
        id: &ManagerId,
    ) -> Result<LockedManagerWorkspace, ManagerStoreError> {
        self.check_root()?;
        let store = Self::at(fs::canonicalize(&self.root)?);
        let resolved = crate::manager_home::resolve(store.root(), id)?;
        let lock = acquire_lock(&resolved.path)?;
        let current = crate::manager_home::resolve(store.root(), id)?;
        if current.path != resolved.path || current.home != resolved.home {
            return Err(ManagerStoreError::Format(
                "Manager location changed while locking".into(),
            ));
        }
        Ok(LockedManagerWorkspace {
            path: current.path,
            snapshot: current.manager,
            registry_root: store.root,
            home: current.home,
            _lock: lock,
        })
    }
}

/// Keeps configuration/history stable across write-ahead persistence and the
/// corresponding native write. Trusted host execution/setup ports use this
/// crate-internal guard; public callers receive results after persistence.
pub(crate) struct LockedManagerWorkspace {
    path: PathBuf,
    snapshot: ManagerWorkspace,
    registry_root: PathBuf,
    home: Option<crate::manager_home::HomeAnchor>,
    _lock: File,
}

impl LockedManagerWorkspace {
    pub(crate) fn snapshot(&self) -> &ManagerWorkspace {
        &self.snapshot
    }

    /// Actual canonical Manager state file, possibly in its own directory.
    /// Atomic replacement keeps its scope; this is not an inode lease.
    pub(crate) fn record_path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn registry_root(&self) -> &Path {
        &self.registry_root
    }

    pub(crate) fn revalidate_location(&self) -> Result<(), ManagerStoreError> {
        if let Some(home) = &self.home {
            crate::manager_home::revalidate(home)?;
        }
        Ok(())
    }

    /// Host setup holds the same Manager lock through CAS and atomic save.
    pub(crate) fn revise(
        &mut self,
        expected_revision: u64,
        changes: &[WorkspaceChange],
        catalog: &ProjectCatalog,
    ) -> Result<(), ManagerStoreError> {
        self.edit(|manager| {
            manager.revise(expected_revision, changes, catalog)?;
            Ok(())
        })
    }

    pub(crate) fn transact(
        &mut self,
        expected_revision: u64,
        request: DecisionRequest,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        self.edit(|manager| {
            reject_host_only_events(manager, &request)?;
            Ok(manager.transact(expected_revision, request)?)
        })
    }

    /// Only DirectoryStartGuard may call this after capturing the OS witness
    /// and scanning every registry record while holding the shared registry lock.
    pub(crate) fn transact_directory_start(
        &mut self,
        expected_revision: u64,
        request: DecisionRequest,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        if request.changes.iter().any(|change| {
            matches!(
                change,
                Change::PrepareOwnedLocalRun(_)
                    | Change::PrepareReceiptAwareLocalRun { .. }
                    | Change::PrepareCommandRun { .. }
            )
        }) {
            return Err(ManagerStoreError::Format(
                "directory start cannot declare owned intent origin".into(),
            ));
        }
        if request
            .changes
            .iter()
            .any(|change| matches!(change, Change::NativeCommand { .. }))
        {
            return Err(ManagerStoreError::Format(
                "command observations require an owned runtime".into(),
            ));
        }
        if request.changes.iter().any(receipt_location_change) {
            return Err(ManagerStoreError::Format(
                "directory start cannot record receipt location facts".into(),
            ));
        }
        if request.changes.iter().any(manager_session_change) {
            return Err(ManagerStoreError::Format(
                "Worker directory start cannot record Manager actor events".into(),
            ));
        }
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    pub(crate) fn transact_registered_receipt_start(
        &mut self,
        expected_revision: u64,
        start: CoordinatedReceiptStart,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let request = start.into_request();
        if !matches!(
            request.changes.as_slice(),
            [
                Change::RegisterReceiptLocation { .. },
                Change::BeginNativeLaunch { .. }
            ] | [
                Change::BindLocalDirectory { .. },
                Change::RegisterReceiptLocation { .. },
                Change::BeginNativeLaunch { .. }
            ]
        ) {
            return Err(ManagerStoreError::Format(
                "invalid registered receipt start".into(),
            ));
        }
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    pub(crate) fn transact_receipt_creation(
        &mut self,
        expected_revision: u64,
        commit: CreatedReceiptCommit,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let (path, manager_id, request) = commit.into_parts();
        if path != self.path
            || &manager_id != self.snapshot.id()
            || !matches!(
                request.changes.as_slice(),
                [Change::ConfirmReceiptLocation { .. }]
            )
        {
            return Err(ManagerStoreError::Format(
                "receipt creation has a foreign original scope".into(),
            ));
        }
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    /// Only the coordinated OS witness/registry scan can create this token.
    pub(crate) fn transact_manager_session_start(
        &mut self,
        expected_revision: u64,
        start: CoordinatedManagerStart,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let request = start.into_request();
        if !matches!(
            request.changes.as_slice(),
            [Change::BeginManagerSession { .. }]
        ) {
            return Err(ManagerStoreError::Format(
                "Manager start requires exactly one actor event".into(),
            ));
        }
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    /// The runtime token follows an actually owned child/manifest observation.
    /// It binds the original record path as well as Manager and session IDs.
    pub(crate) fn transact_manager_session_observation(
        &mut self,
        expected_revision: u64,
        observation: OwnedManagerSessionObservation,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let (path, manager_id, request) = observation.into_parts();
        if path != self.path || &manager_id != self.snapshot.id() {
            return Err(ManagerStoreError::Format(
                "Manager observation does not match the original record scope".into(),
            ));
        }
        if !matches!(
            request.changes.as_slice(),
            [Change::RecordManagerSessionChild { .. }
                | Change::ObserveManagerSessionBinding { .. }
                | Change::ObserveManagerSessionExit { .. }]
        ) {
            return Err(ManagerStoreError::Format(
                "Manager observation requires exactly one owned runtime fact".into(),
            ));
        }
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    pub(crate) fn transact_native_command(
        &mut self,
        commit: crate::manager_native_command::OwnedCommandObservation,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let (path, manager, request) = commit.into_parts();
        if path != self.path
            || manager != *self.snapshot.id()
            || !matches!(request.changes.as_slice(), [Change::NativeCommand { .. }])
        {
            return Err(ManagerStoreError::Format(
                "foreign native command observation".into(),
            ));
        }
        self.edit(|saved| Ok(saved.transact(saved.revision(), request)?))
    }

    /// The opaque commit can only be constructed by the local intent factory.
    pub(crate) fn transact_owned_local_intent(
        &mut self,
        expected_revision: u64,
        commit: OwnedLocalIntentCommit,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let request = commit.into_request();
        self.edit(|manager| Ok(manager.transact(expected_revision, request)?))
    }

    fn edit<T>(
        &mut self,
        change: impl FnOnce(&mut ManagerWorkspace) -> Result<T, ManagerStoreError>,
    ) -> Result<T, ManagerStoreError> {
        self.revalidate_location()?;
        let mut next = self.snapshot.clone();
        let result = change(&mut next)?;
        next.validate()?;
        if next.id() != self.snapshot.id()
            || next.creation_receipt() != self.snapshot.creation_receipt()
            || next.settings().workspace != self.snapshot.settings().workspace
            || !next
                .ledger()
                .history()
                .starts_with(self.snapshot.ledger().history())
        {
            return Err(ManagerStoreError::Format(
                "transaction rewrote Manager identity or history".into(),
            ));
        }
        self.revalidate_location()?;
        if next != self.snapshot {
            write_document(&self.path, &next, false)?;
            self.snapshot = next;
        }
        Ok(result)
    }
}

fn receipt_location_change(change: &Change) -> bool {
    matches!(
        change,
        Change::RegisterReceiptLocation { .. } | Change::ConfirmReceiptLocation { .. }
    )
}

fn manager_session_change(change: &Change) -> bool {
    matches!(
        change,
        Change::BeginManagerSession { .. }
            | Change::RecordManagerSessionChild { .. }
            | Change::ObserveManagerSessionBinding { .. }
            | Change::ObserveManagerSessionExit { .. }
    )
}

fn reject_host_only_events(
    manager: &ManagerWorkspace,
    request: &DecisionRequest,
) -> Result<(), ManagerStoreError> {
    if manager.ledger().decision(&request.source_event).is_none()
        && request
            .changes
            .iter()
            .any(|change| matches!(change, Change::NativeCommand { .. }))
    {
        return Err(ManagerStoreError::Format(
            "native command facts require an owned runtime".into(),
        ));
    }
    if manager.ledger().decision(&request.source_event).is_none()
        && request.changes.iter().any(receipt_location_change)
    {
        return Err(ManagerStoreError::Format(
            "receipt locations require the original host launch registration".into(),
        ));
    }
    if manager.ledger().decision(&request.source_event).is_none()
        && request.changes.iter().any(manager_session_change)
    {
        return Err(ManagerStoreError::Format(
            "new Manager actor events require coordinated start or owned runtime observation"
                .into(),
        ));
    }
    if manager.ledger().decision(&request.source_event).is_none()
        && request
            .changes
            .iter()
            .any(|change| matches!(change, Change::BindLocalDirectory { .. }))
    {
        return Err(ManagerStoreError::Format(
            "new directory binding requires the verified registry coordinator".into(),
        ));
    }
    if manager.ledger().decision(&request.source_event).is_none()
        && request.changes.iter().any(|change| {
            matches!(
                change,
                Change::PrepareOwnedLocalRun(_)
                    | Change::PrepareReceiptAwareLocalRun { .. }
                    | Change::PrepareCommandRun { .. }
            )
        })
    {
        return Err(ManagerStoreError::Format(
            "new owned local intent requires the host identity factory".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager_store::MAX_LEDGER_BYTES;
    use crate::project_catalog_store::{CatalogMutation, FileProjectCatalog};
    use muxdock_core::manager::{Agent, Change, EventId, GoalId, OperationId, TaskId, TaskSpec};
    use muxdock_core::manager_workspace::WorkspaceError;
    use muxdock_core::project_catalog::parse_catalog;
    use std::fs::File;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn settings(workspace: PathBuf) -> ManagerSettings {
        ManagerSettings {
            name: "Manager 管理工程".into(),
            workspace,
            agent: Agent::Codex,
        }
    }
    fn catalog() -> Result<ProjectCatalog, muxdock_core::project_catalog::CatalogError> {
        parse_catalog(
            r#"
version = 2
[[project]]
id = "alpha"
name = "api"
path = "/fixture/api"
target = "local"
[[project]]
id = "beta"
name = "client"
path = "/fixture/client"
target = "local"
"#,
        )
    }
    fn goal(revision: u64, event: &str) -> DecisionRequest {
        DecisionRequest {
            source_event: EventId(event.into()),
            operation_id: OperationId(format!("operation-{event}")),
            expected_revision: revision,
            rationale: "fixture user goal".into(),
            changes: vec![Change::CreateGoal {
                id: GoalId(event.into()),
                objective: "two-project delivery".into(),
                acceptance: "joint validation".into(),
            }],
        }
    }
    fn link(id: &str) -> WorkspaceChange {
        WorkspaceChange::LinkProject {
            project_id: id.into(),
            agent: None,
        }
    }

    #[test]
    fn create_link_two_projects_record_goal_and_reopen_after_tool_change() -> TestResult {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("state");
        let store = FileManagerWorkspaces::at(&root);
        let manager = store.create(settings(dir.path().join("management")))?;
        let id = manager.id();
        let catalog = catalog()?;
        let linked = store.revise(id, 0, &[link("alpha"), link("beta")], &catalog)?;
        assert_eq!(linked.projects().len(), 2);
        let mut decision = goal(0, "joint-goal");
        for project in ["alpha", "beta"] {
            decision.changes.push(Change::CreateTask {
                id: TaskId(format!("task-{project}")),
                goal_id: Some(GoalId("joint-goal".into())),
                project_id: project.into(),
                spec: TaskSpec {
                    objective: project.into(),
                    scope: "fixture".into(),
                    acceptance: "checked".into(),
                },
            });
        }
        let receipt = store.transact(id, 1, decision.clone())?;
        store.revise(
            id,
            1,
            &[WorkspaceChange::UpdateProfile {
                name: "更换管理工具".into(),
                agent: Agent::ClaudeCode,
            }],
            &catalog,
        )?;
        let reopened = FileManagerWorkspaces::at(&root);
        let snapshot = reopened.load(id)?;
        assert_eq!(snapshot.id(), id);
        assert_eq!(snapshot.settings().agent, Agent::ClaudeCode);
        assert_eq!(snapshot.ledger().tasks().len(), 2);
        assert_eq!(snapshot.ledger().revision(), 1);
        assert_eq!(snapshot.revision(), 2);
        assert_eq!(reopened.list()?[0].project_count, 2);

        let path = reopened.path(id)?;
        let before = fs::read(&path)?;
        let sentinel = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_234_567_890);
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(sentinel)?;
        let modified = fs::metadata(&path)?.modified()?;
        decision.operation_id = OperationId("new-operation-same-event".into());
        assert_eq!(reopened.transact(id, 0, decision)?, receipt);
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(fs::metadata(&path)?.modified()?, modified);
        // A no-op setup edit also preserves the saved record and timestamp.
        reopened.revise(id, 2, &[link("alpha")], &catalog)?;
        assert_eq!(fs::metadata(&path)?.modified()?, modified);
        Ok(())
    }

    #[test]
    fn registration_preserves_existing_rules_and_refuses_duplicate_workspace() -> TestResult {
        let dir = tempfile::tempdir()?;
        let workspace = dir.path().join("existing");
        fs::create_dir(&workspace)?;
        fs::create_dir(workspace.join(".claude"))?;
        fs::write(workspace.join("AGENTS.md"), "existing user rules\n")?;
        fs::write(
            workspace.join(".claude/settings.json"),
            "{\"fixture\":true}\n",
        )?;
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        let first = store.create(settings(workspace.clone()))?;
        assert!(first.projects().is_empty());
        assert_eq!(first.ledger().revision(), 0);
        assert_eq!(
            fs::read_to_string(workspace.join("AGENTS.md"))?,
            "existing user rules\n"
        );
        assert_eq!(
            fs::read_to_string(workspace.join(".claude/settings.json"))?,
            "{\"fixture\":true}\n"
        );
        assert_eq!(fs::read_dir(&workspace)?.count(), 2);
        assert!(store.create(settings(workspace.join("."))).is_err());
        let other = store.create(settings(dir.path().join("other")))?;
        assert_ne!(first.id(), other.id()); // Display names may be identical.
        assert_eq!(store.list()?.len(), 2);
        Ok(())
    }

    #[test]
    fn absent_registry_is_read_only_and_lost_registered_record_is_never_recreated() -> TestResult {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("state");
        let store = FileManagerWorkspaces::at(&root);
        let unknown = ManagerId::new("manager-missing".into())?;
        assert!(store.list()?.is_empty());
        assert!(
            matches!(store.load(&unknown), Err(ManagerStoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound)
        );
        assert!(store.transact(&unknown, 0, goal(0, "initial")).is_err());
        assert!(!root.exists());
        let manager = store.create(settings(dir.path().join("workspace")))?;
        let path = store.path(manager.id())?;
        fs::remove_file(&path)?;
        assert!(store.load(manager.id()).is_err());
        assert!(store.transact(manager.id(), 0, goal(0, "lost")).is_err());
        assert!(
            store
                .revise(manager.id(), 0, &[link("alpha")], &catalog()?)
                .is_err()
        );
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn malformed_missing_ledger_foreign_identity_and_size_limit_preserve_bytes() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        let first = store.create(settings(dir.path().join("one")))?;
        let second = store.create(settings(dir.path().join("two")))?;
        let path = store.path(first.id())?;
        let original = fs::read(&path)?;
        let mut missing: serde_json::Value = serde_json::from_slice(&original)?;
        missing
            .as_object_mut()
            .ok_or("fixture object")?
            .remove("ledger");
        let mut future: serde_json::Value = serde_json::from_slice(&original)?;
        future["version"] = 99.into();
        for bytes in [
            b"{broken".to_vec(),
            serde_json::to_vec(&missing)?,
            serde_json::to_vec(&future)?,
            fs::read(store.path(second.id())?)?,
        ] {
            fs::write(&path, &bytes)?;
            assert!(store.load(first.id()).is_err());
            assert!(store.list().is_err());
            assert!(
                store
                    .transact(first.id(), 0, goal(0, "no-overwrite"))
                    .is_err()
            );
            assert!(
                store
                    .revise(first.id(), 0, &[link("alpha")], &catalog()?)
                    .is_err()
            );
            assert_eq!(fs::read(&path)?, bytes);
        }
        let oversized = File::create(&path)?;
        oversized.set_len((MAX_LEDGER_BYTES + 1) as u64)?;
        drop(oversized);
        assert!(matches!(
            store.load(first.id()),
            Err(ManagerStoreError::TooLarge)
        ));
        assert!(matches!(
            store.transact(first.id(), 0, goal(0, "oversized")),
            Err(ManagerStoreError::TooLarge)
        ));
        assert_eq!(fs::metadata(&path)?.len(), (MAX_LEDGER_BYTES + 1) as u64);
        Ok(())
    }

    #[test]
    fn setup_and_ledger_share_one_lock_and_preserve_each_others_revisions() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        let manager = store.create(settings(dir.path().join("workspace")))?;
        let id = manager.id();
        let path = store.path(id)?;
        let before = fs::read(&path)?;
        let held = acquire_lock(&path)?;
        assert!(matches!(
            store.transact(id, 0, goal(0, "busy")),
            Err(ManagerStoreError::Busy)
        ));
        assert!(matches!(
            store.revise(id, 0, &[link("alpha")], &catalog()?),
            Err(ManagerStoreError::Busy)
        ));
        assert_eq!(fs::read(&path)?, before);
        drop(held);
        store.transact(id, 0, goal(0, "saved"))?;
        let linked = store.revise(id, 0, &[link("alpha")], &catalog()?)?;
        assert_eq!(linked.ledger().revision(), 1);
        store.transact(id, 1, goal(1, "second"))?;
        assert_eq!(store.load(id)?.projects().len(), 1);
        assert!(matches!(
            store.revise(id, 0, &[link("beta")], &catalog()?),
            Err(ManagerStoreError::Workspace(
                WorkspaceError::StaleRevision { .. }
            ))
        ));
        let held = acquire_lock(&store.root.join("registry"))?;
        assert!(matches!(
            store.create(settings(dir.path().join("another"))),
            Err(ManagerStoreError::Busy)
        ));
        drop(held);
        assert_eq!(store.list()?.len(), 1);
        Ok(())
    }

    #[test]
    fn linking_legacy_projection_waits_for_existing_catalog_migration() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("projects.toml");
        let legacy =
            "[[project]]\nname = 'existing'\npath = '/fixture/project'\ntarget = 'local'\n";
        fs::write(&path, legacy)?;
        let catalog_store = FileProjectCatalog::new(path.clone());
        let legacy_snapshot = catalog_store.load()?;
        let id = legacy_snapshot.catalog.projects[0].id.clone();
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        let manager = store.create(settings(dir.path().join("workspace")))?;
        assert!(
            store
                .revise(manager.id(), 0, &[link(&id)], &legacy_snapshot.catalog)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, legacy);
        let migrated =
            catalog_store.mutate(&legacy_snapshot, CatalogMutation::Batch(Vec::new()))?;
        let linked = store.revise(manager.id(), 0, &[link(&id)], &migrated.catalog)?;
        assert_eq!(
            linked.resolve_project(&id, &migrated.catalog)?.name,
            "existing"
        );
        Ok(())
    }

    #[test]
    fn invalid_paths_non_files_and_creation_collision_fail_without_overwrite() -> TestResult {
        let dir = tempfile::tempdir()?;
        assert!(matches!(
            FileManagerWorkspaces::at("relative").list(),
            Err(ManagerStoreError::InvalidPath)
        ));
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        assert!(store.create(settings(PathBuf::from("relative"))).is_err());
        assert!(!store.root.exists());
        let manager = store.create(settings(dir.path().join("workspace")))?;
        let path = store.path(manager.id())?;
        let before = fs::read(&path)?;
        assert!(write_document(&path, &manager, true).is_err());
        assert_eq!(fs::read(&path)?, before);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert!(store.load(manager.id()).is_err());
        assert!(
            store
                .transact(manager.id(), 0, goal(0, "directory"))
                .is_err()
        );
        assert!(path.is_dir());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn failed_replacement_returns_no_success_and_preserves_setup_and_ledger() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("state"));
        let manager = store.create(settings(dir.path().join("workspace")))?;
        let path = store.path(manager.id())?;
        let before = fs::read(&path)?;
        let original_permissions = fs::metadata(&path)?.permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly)?;
        let decision = store.transact(manager.id(), 0, goal(0, "failed"));
        let setup = store.revise(manager.id(), 0, &[link("alpha")], &catalog()?);
        fs::set_permissions(&path, original_permissions)?;
        assert!(matches!(decision, Err(ManagerStoreError::Io(_))));
        assert!(matches!(setup, Err(ManagerStoreError::Io(_))));
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(store.load(manager.id())?, manager);
        Ok(())
    }
}
