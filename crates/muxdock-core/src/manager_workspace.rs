//! Persistent Manager identity, workspace and explicitly linked projects.
//!
//! Host-side configuration is separate from native permissions and input
//! ownership. A replaceable session never identifies a Manager (ADR-0118).

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::manager::{
    Agent, Change, DecisionReceipt, DecisionRequest, Delivery, LedgerError, ManagerLedger,
};
use crate::project_catalog::{CatalogSource, ProjectCatalog, ProjectSpec};

const WORKSPACE_VERSION: u32 = 2;
const CREATION_WORKSPACE_VERSION: u32 = 3;

/// Stable ID suitable for a storage filename, never derived from a display name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ManagerId(String);

impl ManagerId {
    /// # Errors
    /// Rejects empty, oversized or non-portable IDs, including path components.
    pub fn new(value: String) -> Result<Self, WorkspaceError> {
        if !value.starts_with("manager-")
            || value.len() <= "manager-".len()
            || value.len() > 128
            || !value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            return Err(WorkspaceError::Invalid("invalid Manager ID"));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ManagerId {
    type Error = WorkspaceError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
impl From<ManagerId> for String {
    fn from(value: ManagerId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerSettings {
    pub name: String,
    /// Local management directory. Linked projects may still be Local/WSL/SSH.
    pub workspace: PathBuf,
    /// Preferred tool for a future session, not a live-session binding.
    pub agent: Agent,
}

impl ManagerSettings {
    /// # Errors
    /// Rejects a blank name or a workspace without an explicit absolute path.
    pub fn validate(&self) -> Result<(), WorkspaceError> {
        nonempty(&self.name)?;
        if !self.workspace.is_absolute() {
            return Err(WorkspaceError::Invalid(
                "Manager workspace must be absolute",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerProject {
    /// None inherits the project's launch selection when a future run is prepared.
    pub agent: Option<Agent>,
}

/// Exact original host settings, before resolving the management directory.
/// This new receipt shape is strict without changing legacy settings decoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationSettings {
    pub name: String,
    pub workspace: PathBuf,
    pub agent: Agent,
}

impl From<ManagerSettings> for CreationSettings {
    fn from(value: ManagerSettings) -> Self {
        Self {
            name: value.name,
            workspace: value.workspace,
            agent: value.agent,
        }
    }
}

/// One original requested member. Order is retained and duplicate IDs are
/// rejected instead of silently replacing a JSON map entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationProject {
    pub project_id: String,
    pub agent: Option<Agent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationRequestSummary {
    pub settings: CreationSettings,
    pub initial_projects: Vec<CreationProject>,
}

/// Host-captured source of an explicitly selected, version-two project catalog.
/// The fingerprint records source bytes; it is not native-agent attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationCatalogSource {
    pub path: PathBuf,
    pub fingerprint: String,
}

/// Immutable result of one explicit host creation intent, saved in the same
/// document as its Manager. It authorizes neither a session nor native input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationReceipt {
    pub request_id: String,
    pub request: CreationRequestSummary,
    pub resolved_workspace: PathBuf,
    pub catalog: Option<CreationCatalogSource>,
    pub initial_configuration_revision: u64,
}

impl CreationReceipt {
    /// # Errors
    /// Rejects incomplete identities, malformed source metadata, duplicate
    /// members, and an initial revision other than the atomic creation's zero.
    pub fn validate(&self) -> Result<(), WorkspaceError> {
        if self.request_id.is_empty()
            || self.request_id.len() > 128
            || !self
                .request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(WorkspaceError::Invalid(
                "invalid Manager creation request ID",
            ));
        }
        let settings = &self.request.settings;
        ManagerSettings {
            name: settings.name.clone(),
            workspace: settings.workspace.clone(),
            agent: settings.agent,
        }
        .validate()?;
        if !self.resolved_workspace.is_absolute() || self.initial_configuration_revision != 0 {
            return Err(WorkspaceError::Invalid("invalid Manager creation result"));
        }
        let mut projects = std::collections::BTreeSet::new();
        for project in &self.request.initial_projects {
            nonempty(&project.project_id)?;
            if !projects.insert(&project.project_id) {
                return Err(WorkspaceError::Invalid("duplicate initial Manager project"));
            }
        }
        if !projects.is_empty() && self.catalog.is_none() {
            return Err(WorkspaceError::Invalid(
                "initial Manager projects require a catalog source",
            ));
        }
        if let Some(catalog) = &self.catalog
            && (!catalog.path.is_absolute()
                || catalog.fingerprint.len() != 64
                || !catalog
                    .fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        {
            return Err(WorkspaceError::Invalid("invalid creation catalog source"));
        }
        Ok(())
    }

    fn projects(&self) -> BTreeMap<String, ManagerProject> {
        self.request
            .initial_projects
            .iter()
            .map(|project| {
                (
                    project.project_id.clone(),
                    ManagerProject {
                        agent: project.agent,
                    },
                )
            })
            .collect()
    }
}

/// Host-configured limit on this Manager's lifetime local launch attempts.
///
/// This does not measure API charges, tokens, elapsed time or remote execution.
/// Unspecified supplies no count limit and grants no new authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeLaunchBudget {
    Unspecified,
    Limited(u64),
}

/// Host/user setup only. Linking is not evidence that the project is understood
/// and starts no agent task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceChange {
    /// Host/user configuration only; never a model-operated ledger event.
    SetNativeLaunchBudget {
        budget: NativeLaunchBudget,
    },
    UpdateProfile {
        name: String,
        agent: Agent,
    },
    LinkProject {
        project_id: String,
        agent: Option<Agent>,
    },
    UnlinkProject {
        project_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceError {
    Invalid(&'static str),
    StaleRevision {
        expected: u64,
        actual: u64,
    },
    Catalog(String),
    UnlinkedProject(String),
    MissingProject(String),
    LocalNativeLaunchBudgetExceeded {
        limit: u64,
        attempted: u64,
        requested: u64,
    },
    Ledger(LedgerError),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => f.write_str(reason),
            Self::StaleRevision { expected, actual } => write!(
                f,
                "Manager configuration revision {actual} does not match expected {expected}"
            ),
            Self::Catalog(reason) => write!(f, "invalid project catalog: {reason}"),
            Self::UnlinkedProject(id) => write!(f, "project '{id}' is not linked to this Manager"),
            Self::MissingProject(id) => {
                write!(f, "linked project '{id}' is missing from the catalog")
            }
            Self::LocalNativeLaunchBudgetExceeded {
                limit,
                attempted,
                requested,
            } => write!(
                f,
                "local native launch budget {limit} exceeded: {attempted} attempts already recorded, {requested} requested"
            ),
            Self::Ledger(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
impl From<LedgerError> for WorkspaceError {
    fn from(value: LedgerError) -> Self {
        Self::Ledger(value)
    }
}

/// Configuration and its ledger form one validated persistence unit.
/// No Default: only explicit creation starts a new ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WorkspaceSnapshot", into = "WorkspaceSnapshot")]
pub struct ManagerWorkspace {
    snapshot_version: u32,
    creation_receipt: Option<CreationReceipt>,
    native_launch_budget: NativeLaunchBudget,
    id: ManagerId,
    settings: ManagerSettings,
    revision: u64,
    projects: BTreeMap<String, ManagerProject>,
    ledger: ManagerLedger,
}

// Versioned extension fields alone have missing-field defaults for old files.
// Explicit null is rejected by their deserializers; version validation requires
// each extension when applicable. Workspace and ledger versions are independent.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceSnapshot {
    version: u32,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_creation"
    )]
    creation_receipt: Option<CreationReceipt>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_budget"
    )]
    native_launch_budget: Option<NativeLaunchBudget>,
    id: ManagerId,
    settings: ManagerSettings,
    revision: u64,
    projects: BTreeMap<String, ManagerProject>,
    ledger: ManagerLedger,
}

impl From<ManagerWorkspace> for WorkspaceSnapshot {
    fn from(value: ManagerWorkspace) -> Self {
        Self {
            version: value.snapshot_version,
            creation_receipt: value.creation_receipt,
            native_launch_budget: (value.snapshot_version >= 2)
                .then_some(value.native_launch_budget),
            id: value.id,
            settings: value.settings,
            revision: value.revision,
            projects: value.projects,
            ledger: value.ledger,
        }
    }
}
impl TryFrom<WorkspaceSnapshot> for ManagerWorkspace {
    type Error = WorkspaceError;
    fn try_from(value: WorkspaceSnapshot) -> Result<Self, Self::Error> {
        let native_launch_budget = match (value.version, value.native_launch_budget) {
            (1, None) => NativeLaunchBudget::Unspecified,
            (WORKSPACE_VERSION | CREATION_WORKSPACE_VERSION, Some(budget)) => budget,
            (1, Some(_)) => {
                return Err(WorkspaceError::Invalid(
                    "version-one workspace cannot contain a native launch budget",
                ));
            }
            (WORKSPACE_VERSION | CREATION_WORKSPACE_VERSION, None) => {
                return Err(WorkspaceError::Invalid(
                    "workspace versions two and three require an explicit native launch budget",
                ));
            }
            _ => {
                return Err(WorkspaceError::Invalid(
                    "unsupported Manager workspace version",
                ));
            }
        };
        let result = Self {
            snapshot_version: value.version,
            creation_receipt: value.creation_receipt,
            native_launch_budget,
            id: value.id,
            settings: value.settings,
            revision: value.revision,
            projects: value.projects,
            ledger: value.ledger,
        };
        result.validate()?;
        Ok(result)
    }
}

fn deserialize_present_creation<'de, D>(
    deserializer: D,
) -> Result<Option<CreationReceipt>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    CreationReceipt::deserialize(deserializer).map(Some)
}

fn deserialize_present_budget<'de, D>(
    deserializer: D,
) -> Result<Option<NativeLaunchBudget>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    NativeLaunchBudget::deserialize(deserializer).map(Some)
}

fn local_native_launch_attempts(ledger: &ManagerLedger) -> u64 {
    ledger
        .runs()
        .values()
        .filter(|run| {
            run.native_launch_attempted && run.location.host == crate::manager::ExecutionHost::Local
        })
        .fold(
            u64::from(ledger.manager_session().is_some()),
            |attempts, _| attempts.saturating_add(1),
        )
}

impl ManagerWorkspace {
    /// Explicitly start a new Manager with no project grants and an empty ledger.
    /// # Errors
    /// Rejects invalid settings.
    pub fn new(id: ManagerId, settings: ManagerSettings) -> Result<Self, WorkspaceError> {
        settings.validate()?;
        Ok(Self {
            snapshot_version: WORKSPACE_VERSION,
            creation_receipt: None,
            native_launch_budget: NativeLaunchBudget::Unspecified,
            id,
            settings,
            revision: 0,
            projects: BTreeMap::new(),
            ledger: ManagerLedger::default(),
        })
    }

    /// Atomically create the original profile, members and creation receipt.
    /// The host supplies resolved paths and the exact parsed source; this pure
    /// constructor performs no filesystem lookup and grants no execution right.
    /// # Errors
    /// Rejects malformed receipts, non-v2 catalogs and missing initial members.
    pub fn new_with_creation(
        id: ManagerId,
        receipt: CreationReceipt,
        catalog: Option<&ProjectCatalog>,
    ) -> Result<Self, WorkspaceError> {
        receipt.validate()?;
        match (&receipt.catalog, catalog) {
            (Some(_), Some(catalog)) if catalog.source == CatalogSource::V2 => {
                catalog
                    .validate()
                    .map_err(|error| WorkspaceError::Catalog(error.to_string()))?;
                for project in &receipt.request.initial_projects {
                    durable_project(catalog, &project.project_id)?;
                }
            }
            (None, None) => {}
            _ => {
                return Err(WorkspaceError::Invalid(
                    "creation catalog does not match receipt source",
                ));
            }
        }
        let settings = ManagerSettings {
            name: receipt.request.settings.name.clone(),
            workspace: receipt.resolved_workspace.clone(),
            agent: receipt.request.settings.agent,
        };
        let result = Self {
            snapshot_version: CREATION_WORKSPACE_VERSION,
            native_launch_budget: NativeLaunchBudget::Unspecified,
            id,
            settings,
            revision: receipt.initial_configuration_revision,
            projects: receipt.projects(),
            ledger: ManagerLedger::default(),
            creation_receipt: Some(receipt),
        };
        result.validate()?;
        Ok(result)
    }

    #[must_use]
    pub fn creation_receipt(&self) -> Option<&CreationReceipt> {
        self.creation_receipt.as_ref()
    }

    #[must_use]
    pub fn id(&self) -> &ManagerId {
        &self.id
    }
    #[must_use]
    pub fn settings(&self) -> &ManagerSettings {
        &self.settings
    }
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }
    #[must_use]
    pub fn projects(&self) -> &BTreeMap<String, ManagerProject> {
        &self.projects
    }
    #[must_use]
    pub fn ledger(&self) -> &ManagerLedger {
        &self.ledger
    }

    /// Configured local launch-attempt limit, independent of external cost.
    #[must_use]
    pub fn native_launch_budget(&self) -> NativeLaunchBudget {
        self.native_launch_budget
    }

    /// All committed local Worker and independent Manager session launch attempts.
    /// Failure, cancellation and stopped work never refund an attempt.
    #[must_use]
    pub fn local_native_launch_attempts(&self) -> u64 {
        local_native_launch_attempts(&self.ledger)
    }

    /// Does not require current catalog membership: removed projects and their
    /// in-flight runs must remain readable, including receipt/stop history.
    /// # Errors
    /// Rejects malformed configuration or ledger history.
    pub fn validate(&self) -> Result<(), WorkspaceError> {
        if !matches!(
            self.snapshot_version,
            1 | WORKSPACE_VERSION | CREATION_WORKSPACE_VERSION
        ) || (self.snapshot_version == 1
            && self.native_launch_budget != NativeLaunchBudget::Unspecified)
        {
            return Err(WorkspaceError::Invalid(
                "invalid Manager workspace schema/budget",
            ));
        }
        self.validate_creation()?;
        self.settings.validate()?;
        for id in self.projects.keys() {
            nonempty(id)?;
        }
        self.ledger.validate()?;
        for protocol in self
            .ledger
            .runs()
            .values()
            .filter_map(|run| run.worker_protocol.as_ref())
        {
            self.require_protocol_owner(protocol)?;
        }
        Ok(())
    }

    fn validate_creation(&self) -> Result<(), WorkspaceError> {
        match (self.snapshot_version, &self.creation_receipt) {
            (1 | WORKSPACE_VERSION, None) => Ok(()),
            (CREATION_WORKSPACE_VERSION, Some(receipt)) => {
                receipt.validate()?;
                if self.revision < receipt.initial_configuration_revision
                    || self.settings.workspace != receipt.resolved_workspace
                {
                    return Err(WorkspaceError::Invalid(
                        "Manager configuration differs from creation result",
                    ));
                }
                if self.revision == receipt.initial_configuration_revision
                    && (self.settings.name != receipt.request.settings.name
                        || self.settings.agent != receipt.request.settings.agent
                        || self.projects != receipt.projects()
                        || self.native_launch_budget != NativeLaunchBudget::Unspecified)
                {
                    return Err(WorkspaceError::Invalid(
                        "initial Manager configuration differs from creation receipt",
                    ));
                }
                Ok(())
            }
            _ => Err(WorkspaceError::Invalid(
                "Manager creation receipt requires workspace version three",
            )),
        }
    }

    /// Resolve by stable ID only. A moved/renamed project remains the same member;
    /// a removed project stays linked but is explicitly unavailable.
    /// # Errors
    /// Rejects unlinked/missing IDs and catalogs whose IDs are not yet durable.
    pub fn resolve_project<'a>(
        &self,
        project_id: &str,
        catalog: &'a ProjectCatalog,
    ) -> Result<&'a ProjectSpec, WorkspaceError> {
        self.require_linked(project_id)?;
        durable_project(catalog, project_id)
    }

    /// Apply setup changes atomically. Workspace and ID are immutable. Selecting
    /// a different preferred agent never takes over or restarts a live session.
    /// # Errors
    /// Rejects stale configuration, invalid fields and non-durable project IDs.
    pub fn revise(
        &mut self,
        expected_revision: u64,
        changes: &[WorkspaceChange],
        catalog: &ProjectCatalog,
    ) -> Result<(), WorkspaceError> {
        self.check_revision(expected_revision)?;
        let mut next = self.clone();
        for change in changes {
            match change {
                WorkspaceChange::SetNativeLaunchBudget { budget } => {
                    next.native_launch_budget = *budget;
                }
                WorkspaceChange::UpdateProfile { name, agent } => {
                    nonempty(name)?;
                    next.settings.name.clone_from(name);
                    next.settings.agent = *agent;
                }
                WorkspaceChange::LinkProject { project_id, agent } => {
                    durable_project(catalog, project_id)?;
                    next.projects
                        .insert(project_id.clone(), ManagerProject { agent: *agent });
                }
                WorkspaceChange::UnlinkProject { project_id } => {
                    next.require_linked(project_id)?;
                    next.projects.remove(project_id);
                }
            }
        }
        if next != *self {
            next.snapshot_version = next.snapshot_version.max(WORKSPACE_VERSION);
            next.revision = self.revision.checked_add(1).ok_or(WorkspaceError::Invalid(
                "Manager configuration revision overflow",
            ))?;
            *self = next;
        }
        Ok(())
    }

    fn require_protocol_owner(
        &self,
        protocol: &crate::manager_worker_protocol::WorkerReceiptProtocol,
    ) -> Result<(), WorkspaceError> {
        if protocol.manager_id != self.id {
            return Err(WorkspaceError::Invalid(
                "Worker protocol belongs to another Manager",
            ));
        }
        Ok(())
    }

    /// Commit a ledger decision against current setup. This enforces project
    /// membership and the configured local launch-attempt limit for new work.
    /// Readiness, native permissions and input ownership remain separate gates.
    /// The dispatcher must resolve the current catalog and recheck execution
    /// gates before sending anything. Replayed actions are historical records.
    /// # Errors
    /// Rejects stale configuration, unlinked work, exceeded local launch limits
    /// and invalid ledger changes. An over-budget batch commits no changes.
    pub fn transact(
        &mut self,
        expected_revision: u64,
        request: DecisionRequest,
    ) -> Result<DecisionReceipt, WorkspaceError> {
        if let Some(receipt) = self.ledger.decision(&request.source_event) {
            return Ok(receipt.clone());
        }
        self.check_revision(expected_revision)?;
        let mut next = self.ledger.clone();
        let changes = request.changes.clone();
        let receipt = next.transact(request)?;
        self.validate_transaction_changes(&next, &changes)?;
        let attempted = self.local_native_launch_attempts();
        let next_attempted = local_native_launch_attempts(&next);
        if next_attempted > attempted
            && let NativeLaunchBudget::Limited(limit) = self.native_launch_budget
            && next_attempted > limit
        {
            return Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
                limit,
                attempted,
                requested: next_attempted - attempted,
            });
        }
        self.snapshot_version = self.snapshot_version.max(WORKSPACE_VERSION);
        self.ledger = next;
        Ok(receipt)
    }

    fn validate_transaction_changes(
        &self,
        next: &ManagerLedger,
        changes: &[Change],
    ) -> Result<(), WorkspaceError> {
        for change in changes {
            if let Change::PrepareReceiptAwareLocalRun { protocol, .. }
            | Change::PrepareCommandRun { protocol, .. } = change
            {
                self.require_protocol_owner(protocol)?;
            }
            match change {
                Change::BeginManagerSession { launch } => {
                    if launch.workspace != self.settings.workspace
                        || launch.agent != self.settings.agent
                    {
                        return Err(WorkspaceError::Invalid(
                            "Manager launch differs from original workspace/profile",
                        ));
                    }
                }
                Change::CreateTask { project_id, .. } => self.require_linked(project_id)?,
                Change::Message(crate::manager_messages::MessageEvent::Append(message))
                    if message.direction == crate::manager_messages::MessageDirection::Outbox
                        && message.kind != crate::manager_messages::MessageKind::CancelRequest =>
                {
                    let task = next
                        .tasks()
                        .get(&message.attribution.task_id)
                        .ok_or(WorkspaceError::Invalid("message has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                Change::PrepareRun(run)
                | Change::PrepareOwnedLocalRun(run)
                | Change::PrepareReceiptAwareLocalRun { request: run, .. }
                | Change::PrepareCommandRun { request: run, .. } => {
                    let task = next
                        .tasks()
                        .get(&run.task_id)
                        .ok_or(WorkspaceError::Invalid("prepared run has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                Change::RecordDelivery {
                    run_id,
                    delivery: Delivery::Sending,
                } => {
                    let run = next
                        .runs()
                        .get(run_id)
                        .ok_or(WorkspaceError::Invalid("delivery has no run"))?;
                    let task = next
                        .tasks()
                        .get(&run.task_id)
                        .ok_or(WorkspaceError::Invalid("delivery has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                Change::BeginNativeLaunch { run } => {
                    let stored = next
                        .runs()
                        .get(&run.run_id)
                        .ok_or(WorkspaceError::Invalid("launch has no run"))?;
                    let task = next
                        .tasks()
                        .get(&stored.task_id)
                        .ok_or(WorkspaceError::Invalid("launch has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                Change::NativeCommand {
                    run,
                    event:
                        crate::manager_command::NativeCommandEvent::BeginWrite
                        | crate::manager_command::NativeCommandEvent::BeginLaunchPrompt,
                } => {
                    let stored = next
                        .runs()
                        .get(&run.run_id)
                        .ok_or(WorkspaceError::Invalid("native input has no run"))?;
                    let task = next
                        .tasks()
                        .get(&stored.task_id)
                        .ok_or(WorkspaceError::Invalid("native input has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                Change::NativeInput { run, event } if event.starts_write() => {
                    let stored = next
                        .runs()
                        .get(&run.run_id)
                        .ok_or(WorkspaceError::Invalid("native input has no run"))?;
                    let task = next
                        .tasks()
                        .get(&stored.task_id)
                        .ok_or(WorkspaceError::Invalid("native input has no task"))?;
                    self.require_linked(&task.project_id)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn require_linked(&self, id: &str) -> Result<(), WorkspaceError> {
        if self.projects.contains_key(id) {
            Ok(())
        } else {
            Err(WorkspaceError::UnlinkedProject(id.to_owned()))
        }
    }
    fn check_revision(&self, expected: u64) -> Result<(), WorkspaceError> {
        if self.revision == expected {
            Ok(())
        } else {
            Err(WorkspaceError::StaleRevision {
                expected,
                actual: self.revision,
            })
        }
    }
}

fn nonempty(value: &str) -> Result<(), WorkspaceError> {
    if value.trim().is_empty() {
        Err(WorkspaceError::Invalid("empty Manager field"))
    } else {
        Ok(())
    }
}
fn durable_project<'a>(
    catalog: &'a ProjectCatalog,
    id: &str,
) -> Result<&'a ProjectSpec, WorkspaceError> {
    // Projected v1 IDs depend on row order. Use the existing backed-up catalog
    // migration before saving any persistent association.
    if catalog.source != CatalogSource::V2 {
        return Err(WorkspaceError::Invalid(
            "save the project catalog as v2 before linking",
        ));
    }
    catalog
        .validate()
        .map_err(|error| WorkspaceError::Catalog(error.to_string()))?;
    catalog
        .projects
        .iter()
        .find(|project| project.id == id)
        .ok_or_else(|| WorkspaceError::MissingProject(id.to_owned()))
}

#[cfg(test)]
#[path = "manager_workspace_creation_tests.rs"]
mod creation_tests;

#[cfg(test)]
#[path = "manager_launch_budget_tests.rs"]
mod launch_budget_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::{
        Delivery, EventId, ExecutionHost, GoalId, LocationSnapshot, OperationId, RunId, RunRef,
        RunRequest, SessionSnapshot, TaskId, TaskSpec,
    };
    use crate::project_catalog::parse_catalog;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn fixture() -> Result<ManagerWorkspace, WorkspaceError> {
        ManagerWorkspace::new(
            ManagerId::new("manager-fixture".into())?,
            ManagerSettings {
                name: "跨项目工作台".into(),
                workspace: std::env::temp_dir().join("manager-core-fixture"),
                agent: Agent::Codex,
            },
        )
    }
    fn catalog() -> Result<ProjectCatalog, crate::project_catalog::CatalogError> {
        parse_catalog(
            r#"
version = 2
[[project]]
id = "alpha"
name = "same name"
path = "/fixture/alpha"
target = "local"
[[project]]
id = "beta"
name = "same name"
path = "/fixture/beta"
target = "local"
"#,
        )
    }
    fn link(id: &str) -> WorkspaceChange {
        WorkspaceChange::LinkProject {
            project_id: id.into(),
            agent: None,
        }
    }
    fn request(revision: u64, event: &str, changes: Vec<Change>) -> DecisionRequest {
        DecisionRequest {
            source_event: EventId(event.into()),
            operation_id: OperationId(format!("op-{event}")),
            expected_revision: revision,
            rationale: "fixture decision".into(),
            changes,
        }
    }
    fn task(project: &str) -> Change {
        Change::CreateTask {
            id: TaskId("task".into()),
            goal_id: None,
            project_id: project.into(),
            spec: TaskSpec {
                objective: "deliver".into(),
                scope: "fixture".into(),
                acceptance: "check".into(),
            },
        }
    }
    fn run(id: &str) -> Change {
        Change::PrepareRun(RunRequest {
            id: RunId(id.into()),
            task_id: TaskId("task".into()),
            task_revision: 1,
            location: LocationSnapshot {
                location_id: "old-location".into(),
                version: 1,
                host: ExecutionHost::Ssh {
                    host_id: "old-host".into(),
                },
                directory: "/old/project".into(),
            },
            session: SessionSnapshot {
                agent: Agent::OpenCode,
                launch_id: format!("launch-{id}"),
                native_session_id: Some("native".into()),
            },
            input: "fixture task".into(),
        })
    }

    #[test]
    fn identity_and_two_members_survive_manager_tool_changes() -> TestResult {
        let mut manager = fixture()?;
        assert!(manager.projects().is_empty());
        let catalog = catalog()?;
        manager.revise(
            0,
            &[
                link("alpha"),
                WorkspaceChange::LinkProject {
                    project_id: "beta".into(),
                    agent: Some(Agent::ClaudeCode),
                },
            ],
            &catalog,
        )?;
        manager.transact(1, request(0, "task-event", vec![task("alpha")]))?;
        let ledger = manager.ledger().clone();
        let identity = manager.id().clone();
        for agent in [Agent::ClaudeCode, Agent::OpenCode, Agent::Codex] {
            manager.revise(
                manager.revision(),
                &[WorkspaceChange::UpdateProfile {
                    name: "renamed manager".into(),
                    agent,
                }],
                &catalog,
            )?;
            manager = serde_json::from_slice(&serde_json::to_vec(&manager)?)?;
            assert_eq!(manager.id(), &identity);
            assert_eq!(manager.settings().agent, agent);
            assert_eq!(manager.projects().len(), 2);
            assert_eq!(manager.projects()["alpha"].agent, None);
            assert_eq!(manager.projects()["beta"].agent, Some(Agent::ClaudeCode));
            assert_eq!(manager.ledger(), &ledger);
        }
        Ok(())
    }

    #[test]
    fn resolution_keeps_stable_membership_across_rename_move_and_removal() -> TestResult {
        let mut manager = fixture()?;
        let mut catalog = catalog()?;
        manager.revise(0, &[link("alpha")], &catalog)?;
        catalog.projects[0].name = "renamed".into();
        catalog.projects[0].path = "/new/location".into();
        assert_eq!(
            manager.resolve_project("alpha", &catalog)?.path,
            "/new/location"
        );
        catalog.projects.remove(0);
        assert!(matches!(
            manager.resolve_project("alpha", &catalog),
            Err(WorkspaceError::MissingProject(_))
        ));
        assert!(manager.projects().contains_key("alpha"));
        assert!(matches!(
            manager.resolve_project("beta", &catalog),
            Err(WorkspaceError::UnlinkedProject(_))
        ));
        // Catalog removal never makes saved history unreadable.
        manager.validate()?;
        Ok(())
    }

    #[test]
    fn setup_requires_durable_ids_and_failed_batches_or_stale_edits_do_not_commit() -> TestResult {
        let mut manager = fixture()?;
        let mut catalog = catalog()?;
        let before = manager.clone();
        catalog.source = CatalogSource::V1Projected;
        assert!(manager.revise(0, &[link("alpha")], &catalog).is_err());
        catalog.source = CatalogSource::V2;
        assert!(
            manager
                .revise(
                    0,
                    &[
                        WorkspaceChange::UpdateProfile {
                            name: "must roll back".into(),
                            agent: Agent::OpenCode
                        },
                        link("missing"),
                    ],
                    &catalog
                )
                .is_err()
        );
        assert_eq!(manager, before);
        manager.revise(0, &[link("alpha")], &catalog)?;
        let linked = manager.clone();
        assert!(matches!(
            manager.revise(0, &[link("beta")], &catalog),
            Err(WorkspaceError::StaleRevision { .. })
        ));
        assert_eq!(manager, linked);
        manager.revise(1, &[link("alpha")], &catalog)?;
        assert_eq!(manager, linked);
        Ok(())
    }

    #[test]
    fn unlinked_task_and_stale_configuration_roll_back_complete_decisions() -> TestResult {
        let mut manager = fixture()?;
        let before = manager.clone();
        let decision = request(
            0,
            "event",
            vec![
                Change::CreateGoal {
                    id: GoalId("goal".into()),
                    objective: "combined".into(),
                    acceptance: "joint".into(),
                },
                task("alpha"),
            ],
        );
        assert!(matches!(
            manager.transact(0, decision.clone()),
            Err(WorkspaceError::UnlinkedProject(_))
        ));
        assert_eq!(manager, before);
        manager.revise(0, &[link("alpha")], &catalog()?)?;
        assert!(matches!(
            manager.transact(0, decision.clone()),
            Err(WorkspaceError::StaleRevision { .. })
        ));
        assert_eq!(manager.ledger().revision(), 0);
        manager.transact(1, decision)?;
        assert_eq!(manager.ledger().goals().len(), 1);
        assert_eq!(manager.ledger().tasks().len(), 1);
        Ok(())
    }

    #[test]
    fn unlink_blocks_dispatch_but_old_run_receipts_and_event_replay_survive() -> TestResult {
        let mut manager = fixture()?;
        let catalog = catalog()?;
        manager.revise(0, &[link("alpha")], &catalog)?;
        let initial = request(0, "prepare", vec![task("alpha"), run("run")]);
        let receipt = manager.transact(1, initial.clone())?;
        let snapshot = manager.ledger().runs()[&RunId("run".into())].clone();
        let unlink = WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        };
        manager.revise(1, std::slice::from_ref(&unlink), &catalog)?;
        let sending = request(
            1,
            "sending",
            vec![Change::RecordDelivery {
                run_id: RunId("run".into()),
                delivery: Delivery::Sending,
            }],
        );
        assert!(matches!(
            manager.transact(2, sending.clone()),
            Err(WorkspaceError::UnlinkedProject(_))
        ));
        let mut replay = initial;
        replay.operation_id = OperationId("different-op".into());
        assert_eq!(manager.transact(0, replay)?, receipt);
        assert_eq!(manager.ledger().revision(), 1);
        manager.revise(2, &[link("alpha")], &catalog)?;
        manager.transact(3, sending)?;
        manager.revise(3, &[unlink], &catalog)?;
        let reference = RunRef {
            run_id: RunId("run".into()),
            task_revision: 1,
            launch_id: "launch-run".into(),
        };
        manager.transact(
            4,
            request(
                2,
                "old-report",
                vec![
                    Change::RecordDelivery {
                        run_id: RunId("run".into()),
                        delivery: Delivery::Sent,
                    },
                    Change::Report {
                        run: reference.clone(),
                        report: "old host delivered".into(),
                    },
                    Change::ConfirmStopped {
                        run: reference,
                        evidence: "independently verified".into(),
                    },
                ],
            ),
        )?;
        let stored = &manager.ledger().runs()[&RunId("run".into())];
        assert_eq!(stored.location, snapshot.location);
        assert_eq!(stored.session, snapshot.session);
        assert!(stored.report.is_some());
        assert!(stored.stopped_evidence.is_some());
        assert!(matches!(
            manager.transact(4, request(3, "retry", vec![run("new")])),
            Err(WorkspaceError::UnlinkedProject(_))
        ));
        assert_eq!(manager.ledger().runs().len(), 1);
        let restored: ManagerWorkspace = serde_json::from_slice(&serde_json::to_vec(&manager)?)?;
        assert_eq!(restored, manager);
        Ok(())
    }

    #[test]
    fn missing_ledger_unknown_schema_and_invalid_history_cannot_restore() -> TestResult {
        let original = serde_json::to_value(fixture()?)?;
        for key in ["id", "settings", "projects", "ledger", "revision"] {
            let mut damaged = original.clone();
            damaged.as_object_mut().ok_or("fixture object")?.remove(key);
            assert!(serde_json::from_value::<ManagerWorkspace>(damaged).is_err());
        }
        let mut damaged = original.clone();
        damaged["version"] = 999.into();
        assert!(serde_json::from_value::<ManagerWorkspace>(damaged).is_err());
        let mut damaged = original;
        damaged["ledger"] = serde_json::json!({"version": 999, "decisions": []});
        assert!(serde_json::from_value::<ManagerWorkspace>(damaged).is_err());
        Ok(())
    }

    #[test]
    fn manager_ids_cannot_alias_names_or_escape_the_registry() {
        for id in [
            "",
            "manager-",
            "../manager-other",
            "manager-a/b",
            "manager-a\\b",
            "manager-a.json",
            "manager-Upper",
            "CON",
            "manager-a:b",
            "manager-a ",
        ] {
            assert!(ManagerId::new(id.into()).is_err(), "{id}");
        }
    }

    #[test]
    fn manager_messages_unlink_blocks_new_outbox_but_preserves_original_inbox_and_acks()
    -> TestResult {
        use crate::manager_messages::{
            MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId,
            MessageKind,
        };
        let mut manager = fixture()?;
        let catalog = catalog()?;
        manager.revise(0, &[link("alpha")], &catalog)?;
        manager.transact(1, request(0, "setup", vec![task("alpha"), run("run")]))?;
        let message = MessageDraft {
            id: MessageId("outbox".into()),
            attribution: MessageAttribution {
                task_id: TaskId("task".into()),
                task_revision: 1,
                run: Some(RunRef {
                    run_id: RunId("run".into()),
                    task_revision: 1,
                    launch_id: "launch-run".into(),
                }),
            },
            direction: MessageDirection::Outbox,
            kind: MessageKind::Question,
            body: "question".into(),
        };
        manager.transact(
            1,
            request(
                1,
                "outbox",
                vec![Change::Message(MessageEvent::Append(message.clone()))],
            ),
        )?;
        let reference = manager.ledger().messages().messages()[&message.id].reference();
        manager.revise(
            1,
            &[WorkspaceChange::UnlinkProject {
                project_id: "alpha".into(),
            }],
            &catalog,
        )?;
        let before = manager.clone();
        let mut new_outbox = message.clone();
        new_outbox.id = MessageId("new-outbox".into());
        assert!(
            manager
                .transact(
                    2,
                    request(
                        2,
                        "blocked",
                        vec![Change::Message(MessageEvent::Append(new_outbox))]
                    )
                )
                .is_err()
        );
        assert_eq!(manager, before);
        let mut inbox = message;
        inbox.id = MessageId("late-inbox".into());
        inbox.direction = MessageDirection::Inbox;
        manager.transact(
            2,
            request(
                2,
                "late-receipt",
                vec![
                    Change::Message(MessageEvent::Append(inbox)),
                    Change::Message(MessageEvent::AcknowledgeReceipt(reference)),
                ],
            ),
        )?;
        assert_eq!(manager.ledger().messages().pending_inbox(10).len(), 1);
        assert!(manager.ledger().messages().pending_outbox(10).is_empty());
        manager.validate()?;
        Ok(())
    }
}
