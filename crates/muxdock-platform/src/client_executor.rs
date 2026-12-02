//! Client-side execution planning for Agent Bridge.
//!
//! The planner maps opaque wire capability IDs to Client-owned local or SSH
//! targets. It produces the same structured [`SpawnConfig`] used by MuxDock's
//! existing launch path. The optional local runtime owns one PTY child and
//! returns bounded execution events; it does not open a network connection or
//! grant a Host filesystem access. Client approval and OS isolation remain
//! separate policy layers.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    fs::{self, OpenOptions},
    io::Read,
    io::Write,
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use muxdock_core::profile::SshTarget;
use muxdock_core::vt::shared_screen::SharedScreen;
use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use muxdock_share_proto::{
    execution::{
        CapabilityAdvertisementV1, CapabilityCallArgsV1, CapabilityCallV1, CapabilityEventV1,
        CapabilityResultV1, ExecuteRequestV1, ExecutionCapabilityKindV1, ExecutionCapabilityV1,
        ExecutionErrorCodeV1, ExecutionEventV1, ExecutionOperationV1, ExecutionOutputStreamV1,
        ExecutionResultV1, ExecutionTerminationV1,
    },
    execution_state::{Admission, BridgeStateError, ExecutorGate},
};
use serde::{Deserialize, Serialize};

use crate::{
    SpawnConfig,
    pty::{Pty, PtySize, spawn_pty},
    ssh::{RemoteCommand, RemoteInvocation, plan_ssh},
};

/// A Client-owned target behind one opaque capability ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientExecutorTarget {
    /// A canonical local workspace root selected by the Client user.
    LocalWorkspace { root: PathBuf },
    /// An SSH alias and remote project root selected by the Client user.
    SshTarget { target: SshTarget },
}

/// One capability and its Client-only target mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientExecutorCapability {
    pub capability: ExecutionCapabilityV1,
    pub target: ClientExecutorTarget,
}

/// One exact Client-approved command invocation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientExecutorCommandRule {
    /// The Client capability to which this exact invocation is approved.
    #[serde(default = "default_rule_capability_id")]
    pub capability_id: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd_relative: String,
    pub max_timeout_ms: u64,
}

fn default_rule_capability_id() -> String {
    "workspace".to_owned()
}

const POLICY_MAX_BYTES: usize = 128 * 1024;
const POLICY_MAX_COMMANDS: usize = 128;
/// Maximum bytes returned by one local file read through Agent Bridge.
pub const FILE_READ_MAX_BYTES: usize = 128 * 1024;
/// Maximum bytes written by one local file write through Agent Bridge.
pub const FILE_WRITE_MAX_BYTES: usize = 32 * 1024;

/// One exact, Client-approved local file operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientExecutorFileRule {
    pub capability_id: String,
    pub operation: ExecutionOperationV1,
    pub path_relative: String,
    pub max_bytes: u64,
    #[serde(default)]
    pub allow_overwrite: bool,
    pub max_timeout_ms: u64,
}

/// Client-side local file policy. Empty means deny all file operations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientExecutorFilePolicy {
    pub version: u16,
    pub files: Vec<ClientExecutorFileRule>,
}

impl ClientExecutorFilePolicy {
    #[must_use]
    pub const fn deny_all() -> Self {
        Self {
            version: 1,
            files: Vec::new(),
        }
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, ClientExecutorError> {
        if bytes.len() > POLICY_MAX_BYTES {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        let policy: Self =
            serde_json::from_slice(bytes).map_err(|_| ClientExecutorError::PolicyInvalid)?;
        policy.validate()?;
        Ok(policy)
    }

    pub fn validate(&self) -> Result<(), ClientExecutorError> {
        if self.version != 1 || self.files.len() > POLICY_MAX_COMMANDS {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        let mut seen = BTreeSet::new();
        for rule in &self.files {
            if !matches!(
                rule.operation,
                ExecutionOperationV1::ReadFile | ExecutionOperationV1::WriteFile
            ) || rule.capability_id.is_empty()
                || rule.path_relative.is_empty()
                || rule.path_relative.contains('\0')
                || rule.path_relative.contains(['*', '?'])
                || rule.path_relative.starts_with('/')
                || rule.path_relative.split('/').any(|part| part == "..")
                || rule.max_timeout_ms == 0
                || rule.max_bytes == 0
                || rule.max_bytes > (FILE_READ_MAX_BYTES as u64).max(FILE_WRITE_MAX_BYTES as u64)
            {
                return Err(ClientExecutorError::PolicyInvalid);
            }
            let call = CapabilityCallV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "file-policy".into(),
                run_id: "file-policy".into(),
                capability_id: rule.capability_id.clone(),
                operation: rule.operation,
                args: match rule.operation {
                    ExecutionOperationV1::ReadFile => CapabilityCallArgsV1::ReadFile {
                        path_relative: rule.path_relative.clone(),
                        max_bytes: rule.max_bytes,
                    },
                    ExecutionOperationV1::WriteFile => CapabilityCallArgsV1::WriteFile {
                        path_relative: rule.path_relative.clone(),
                        bytes: vec![
                            0;
                            usize::try_from(rule.max_bytes)
                                .unwrap_or(usize::MAX)
                                .min(FILE_WRITE_MAX_BYTES)
                        ],
                        overwrite: rule.allow_overwrite,
                    },
                    ExecutionOperationV1::Execute => unreachable!(),
                },
                timeout_ms: rule.max_timeout_ms,
            };
            call.validate()
                .map_err(|_| ClientExecutorError::PolicyInvalid)?;
            if matches!(rule.operation, ExecutionOperationV1::WriteFile)
                && rule.max_bytes > FILE_WRITE_MAX_BYTES as u64
            {
                return Err(ClientExecutorError::PolicyInvalid);
            }
            if !seen.insert((&rule.capability_id, rule.operation, &rule.path_relative)) {
                return Err(ClientExecutorError::PolicyInvalid);
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| ClientExecutorError::PolicyInvalid)?
            .len()
            > POLICY_MAX_BYTES
        {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        Ok(())
    }
}

/// Client-side command policy. The Host cannot add rules through the wire.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientExecutorPolicy {
    pub version: u16,
    pub commands: Vec<ClientExecutorCommandRule>,
}

impl ClientExecutorPolicy {
    /// A valid policy that authorizes no commands.
    #[must_use]
    pub const fn deny_all() -> Self {
        Self {
            version: 1,
            commands: Vec::new(),
        }
    }

    /// Parse and validate a Client-owned policy file.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ClientExecutorError> {
        if bytes.len() > POLICY_MAX_BYTES {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        let policy: Self =
            serde_json::from_slice(bytes).map_err(|_| ClientExecutorError::PolicyInvalid)?;
        policy.validate()?;
        Ok(policy)
    }

    fn validate(&self) -> Result<(), ClientExecutorError> {
        if self.version != 1 || self.commands.len() > POLICY_MAX_COMMANDS {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        let mut invocations = BTreeSet::new();
        for rule in &self.commands {
            let request = ExecuteRequestV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "policy".into(),
                run_id: "policy".into(),
                capability_id: rule.capability_id.clone(),
                cwd_relative: rule.cwd_relative.clone(),
                argv: rule.argv.clone(),
                timeout_ms: rule.max_timeout_ms,
            };
            request
                .validate()
                .map_err(|_| ClientExecutorError::PolicyInvalid)?;
            if !invocations.insert((&rule.capability_id, &rule.cwd_relative, &rule.argv)) {
                return Err(ClientExecutorError::PolicyInvalid);
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| ClientExecutorError::PolicyInvalid)?
            .len()
            > POLICY_MAX_BYTES
        {
            return Err(ClientExecutorError::PolicyInvalid);
        }
        Ok(())
    }

    fn allows(&self, request: &ExecuteRequestV1) -> bool {
        self.commands.iter().any(|rule| {
            let same_invocation = rule.capability_id == request.capability_id
                && rule.argv == request.argv
                && rule.cwd_relative == request.cwd_relative;
            let timeout_allowed = request.timeout_ms <= rule.max_timeout_ms;
            same_invocation && timeout_allowed
        })
    }
}

impl ClientExecutorCapability {
    /// Construct a local workspace capability after canonicalizing its root.
    ///
    /// # Errors
    /// Returns [`ClientExecutorError::Path`] when the root cannot be
    /// canonicalized or does not name a directory.
    pub fn local(
        capability_id: impl Into<String>,
        label: impl Into<String>,
        root: impl Into<PathBuf>,
        max_timeout_ms: u64,
    ) -> Result<Self, ClientExecutorError> {
        let root = canonical_directory(root.into())?;
        Ok(Self {
            capability: ExecutionCapabilityV1 {
                capability_id: capability_id.into(),
                kind: ExecutionCapabilityKindV1::LocalWorkspace,
                label: label.into(),
                operations: vec![muxdock_share_proto::execution::ExecutionOperationV1::Execute],
                max_timeout_ms,
            },
            target: ClientExecutorTarget::LocalWorkspace { root },
        })
    }

    /// Construct an SSH capability. The SSH alias and credentials remain only
    /// in the Client-side `SshTarget` mapping.
    #[must_use]
    pub fn ssh(
        capability_id: impl Into<String>,
        label: impl Into<String>,
        target: SshTarget,
        max_timeout_ms: u64,
    ) -> Self {
        Self {
            capability: ExecutionCapabilityV1 {
                capability_id: capability_id.into(),
                kind: ExecutionCapabilityKindV1::SshTarget,
                label: label.into(),
                operations: vec![muxdock_share_proto::execution::ExecutionOperationV1::Execute],
                max_timeout_ms,
            },
            target: ClientExecutorTarget::SshTarget { target },
        }
    }
}

/// A validated process plan that the Client runtime may approve and spawn.
#[derive(Clone, Debug)]
pub struct ClientExecutionPlan {
    pub request_id: String,
    pub run_id: String,
    pub spawn: SpawnConfig,
}

/// Planning failures. None of these errors include secret target details.
#[derive(Debug)]
pub enum ClientExecutorError {
    InvalidCapability(BridgeStateError),
    UnknownCapability,
    DuplicateRequest,
    Replay,
    CapabilityKindMismatch,
    Path(std::io::Error),
    OutsideCapability,
    PolicyDenied,
    CapabilityOperationDenied,
    PolicyInvalid,
    FilePolicyDenied,
    Runtime(String),
}

impl fmt::Display for ClientExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCapability(_) => "Client capability or request is invalid",
            Self::UnknownCapability => "Client capability is unavailable",
            Self::DuplicateRequest => "Client request was already admitted",
            Self::Replay => "Client request has a cached completion",
            Self::CapabilityKindMismatch => "Client capability target kind does not match request",
            Self::Path(_) => "Client workspace path could not be resolved",
            Self::OutsideCapability => "Client working directory is outside its capability root",
            Self::PolicyDenied => "Client command is not approved by policy",
            Self::CapabilityOperationDenied => "Client capability does not permit this operation",
            Self::PolicyInvalid => "Client command policy is invalid",
            Self::FilePolicyDenied => "Client file operation is not approved by policy",
            Self::Runtime(_) => "Client executor runtime could not start",
        })
    }
}

impl Error for ClientExecutorError {
    // Keep client-only paths out of generic error-chain logging. The wire
    // failure mapping uses the redacted Display text above.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        None
    }
}

/// Client-side capability registry and request planner.
pub struct ClientExecutorPlanner {
    capabilities: CapabilityAdvertisementV1,
    targets: BTreeMap<String, ClientExecutorTarget>,
    policy: ClientExecutorPolicy,
    file_policy: ClientExecutorFilePolicy,
    gate: ExecutorGate,
}

impl ClientExecutorPlanner {
    /// Create a planner that advertises capabilities but denies all commands.
    /// Use `new_with_policy` to approve exact invocations explicitly.
    ///
    /// # Errors
    /// Returns [`ClientExecutorError::InvalidCapability`] when the advertised
    /// capability set is malformed or contains duplicate IDs.
    pub fn new(entries: Vec<ClientExecutorCapability>) -> Result<Self, ClientExecutorError> {
        Self::new_with_policy(entries, ClientExecutorPolicy::deny_all())
    }

    /// Create a planner with an exact Client-approved command policy.
    pub fn new_with_policy(
        entries: Vec<ClientExecutorCapability>,
        policy: ClientExecutorPolicy,
    ) -> Result<Self, ClientExecutorError> {
        Self::new_with_policies(entries, policy, ClientExecutorFilePolicy::deny_all())
    }

    /// Create a planner with exact command and local file policies.
    pub fn new_with_policies(
        mut entries: Vec<ClientExecutorCapability>,
        policy: ClientExecutorPolicy,
        file_policy: ClientExecutorFilePolicy,
    ) -> Result<Self, ClientExecutorError> {
        policy.validate()?;
        file_policy.validate()?;
        for rule in &file_policy.files {
            let entry = entries
                .iter()
                .find(|entry| entry.capability.capability_id == rule.capability_id)
                .ok_or(ClientExecutorError::UnknownCapability)?;
            if !matches!(&entry.target, ClientExecutorTarget::LocalWorkspace { .. })
                || rule.max_timeout_ms > entry.capability.max_timeout_ms
            {
                return Err(ClientExecutorError::CapabilityOperationDenied);
            }
        }
        for entry in &mut entries {
            let allowed = |operation| {
                operation == ExecutionOperationV1::Execute
                    || (matches!(&entry.target, ClientExecutorTarget::LocalWorkspace { .. })
                        && file_policy.files.iter().any(|rule| {
                            rule.capability_id == entry.capability.capability_id
                                && rule.operation == operation
                        }))
            };
            entry
                .capability
                .operations
                .retain(|operation| allowed(*operation));
        }
        // A capability with no Client-approved operation must not be
        // advertised; the wire validator rejects an empty operation list.
        entries.retain(|entry| !entry.capability.operations.is_empty());
        let mut targets = BTreeMap::new();
        let mut capabilities = Vec::with_capacity(entries.len());
        for entry in entries {
            let kind_matches = matches!(
                (&entry.capability.kind, &entry.target),
                (
                    ExecutionCapabilityKindV1::LocalWorkspace,
                    ClientExecutorTarget::LocalWorkspace { .. }
                ) | (
                    ExecutionCapabilityKindV1::SshTarget,
                    ClientExecutorTarget::SshTarget { .. }
                )
            );
            if !kind_matches {
                return Err(ClientExecutorError::CapabilityKindMismatch);
            }
            if let ClientExecutorTarget::LocalWorkspace { root } = &entry.target
                && !root.is_dir()
            {
                return Err(ClientExecutorError::Path(std::io::Error::new(
                    std::io::ErrorKind::NotADirectory,
                    "Client workspace must be a directory",
                )));
            }
            if targets
                .insert(entry.capability.capability_id.clone(), entry.target)
                .is_some()
            {
                return Err(ClientExecutorError::InvalidCapability(
                    BridgeStateError::InvalidPayload,
                ));
            }
            capabilities.push(entry.capability);
        }
        let advertisement = CapabilityAdvertisementV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            generation: 1,
            capabilities,
        };
        let gate = ExecutorGate::new(advertisement.clone())
            .map_err(ClientExecutorError::InvalidCapability)?;
        Ok(Self {
            capabilities: advertisement,
            targets,
            policy,
            file_policy,
            gate,
        })
    }

    /// Return the opaque advertisement to send to the Host through the Broker.
    #[must_use]
    pub const fn advertisement(&self) -> &CapabilityAdvertisementV1 {
        &self.capabilities
    }

    /// Admit one request and turn it into a Client-local process plan.
    ///
    /// This method does not spawn. The caller must obtain any required Client
    /// approval and then use the plan with the selected process runtime.
    ///
    /// # Errors
    /// Returns a policy, replay, capability, or path error before process start.
    pub fn plan(
        &mut self,
        request: &ExecuteRequestV1,
    ) -> Result<ClientExecutionPlan, ClientExecutorError> {
        match self
            .gate
            .admit(request)
            .map_err(ClientExecutorError::InvalidCapability)?
        {
            Admission::Execute => {}
            Admission::AlreadyAccepted => return Err(ClientExecutorError::DuplicateRequest),
            Admission::Replay(_) | Admission::CapabilityReplay(_) => {
                return Err(ClientExecutorError::Replay);
            }
        }
        // Admission freezes the request fingerprint before Client policy or
        // filesystem resolution can reject it. A denied ID cannot later be
        // repurposed into an approved command, even after the filesystem changes.
        let result = self.plan_admitted(request);
        if let Err(error) = &result {
            let _ = self.failure_event(request, error);
        }
        result
    }

    fn plan_admitted(
        &self,
        request: &ExecuteRequestV1,
    ) -> Result<ClientExecutionPlan, ClientExecutorError> {
        if !self.policy.allows(request) {
            return Err(ClientExecutorError::PolicyDenied);
        }
        let target = self
            .targets
            .get(&request.capability_id)
            .ok_or(ClientExecutorError::UnknownCapability)?;
        let spawn = match target {
            ClientExecutorTarget::LocalWorkspace { root } => {
                let cwd = resolve_local_cwd(root, &request.cwd_relative)?;
                SpawnConfig {
                    program: request.argv[0].clone(),
                    args: request.argv[1..].to_vec(),
                    cwd: Some(cwd),
                    env: std::collections::HashMap::new(),
                }
            }
            ClientExecutorTarget::SshTarget { target } => {
                let mut target = target.clone();
                target.cwd = join_remote_root(&target.cwd, &request.cwd_relative);
                plan_ssh(
                    &target,
                    RemoteCommand {
                        cwd: target.cwd.clone(),
                        preflight: Vec::new(),
                        env: std::collections::BTreeMap::new(),
                        invocation: RemoteInvocation::Program {
                            program: request.argv[0].clone(),
                            args: request.argv[1..].to_vec(),
                        },
                    },
                )
            }
        };
        Ok(ClientExecutionPlan {
            request_id: request.request_id.clone(),
            run_id: request.run_id.clone(),
            spawn,
        })
    }

    /// Execute one typed local file capability call.
    ///
    /// File operations are deliberately separate from the command PTY path:
    /// they resolve only under a canonical local workspace and enforce the
    /// protocol's byte bounds before touching disk. The advertised capability
    /// must contain the requested operation.
    #[allow(clippy::too_many_lines)]
    pub fn execute_capability_call(
        &mut self,
        call: &CapabilityCallV1,
    ) -> Result<CapabilityEventV1, ClientExecutorError> {
        call.validate()
            .map_err(|_| ClientExecutorError::PolicyInvalid)?;
        let capability = self
            .capabilities
            .capabilities
            .iter()
            .find(|capability| capability.capability_id == call.capability_id)
            .ok_or(ClientExecutorError::UnknownCapability)?;
        if !capability.operations.contains(&call.operation) {
            return Err(ClientExecutorError::FilePolicyDenied);
        }
        let ClientExecutorTarget::LocalWorkspace { root } =
            self.targets
                .get(&call.capability_id)
                .ok_or(ClientExecutorError::UnknownCapability)?
        else {
            return Err(ClientExecutorError::FilePolicyDenied);
        };
        let rule = self
            .file_policy
            .files
            .iter()
            .find(|rule| {
                rule.capability_id == call.capability_id
                    && rule.operation == call.operation
                    && match &call.args {
                        CapabilityCallArgsV1::ReadFile {
                            path_relative,
                            max_bytes,
                        } => path_relative == &rule.path_relative && *max_bytes <= rule.max_bytes,
                        CapabilityCallArgsV1::WriteFile {
                            path_relative,
                            bytes,
                            overwrite,
                        } => {
                            path_relative == &rule.path_relative
                                && u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= rule.max_bytes
                                && (!*overwrite || rule.allow_overwrite)
                        }
                        CapabilityCallArgsV1::Execute { .. } => false,
                    }
            })
            .ok_or(ClientExecutorError::FilePolicyDenied)?;
        if call.timeout_ms > rule.max_timeout_ms {
            return Err(ClientExecutorError::FilePolicyDenied);
        }
        match self
            .gate
            .admit_call(call)
            .map_err(ClientExecutorError::InvalidCapability)?
        {
            Admission::Execute => {}
            Admission::AlreadyAccepted => return Err(ClientExecutorError::DuplicateRequest),
            Admission::Replay(_) | Admission::CapabilityReplay(_) => {
                return Err(ClientExecutorError::Replay);
            }
        }
        let result = match (&call.operation, &call.args) {
            (
                ExecutionOperationV1::ReadFile,
                CapabilityCallArgsV1::ReadFile {
                    path_relative,
                    max_bytes,
                },
            ) => Self::read_local_file(root, path_relative, *max_bytes),
            (
                ExecutionOperationV1::WriteFile,
                CapabilityCallArgsV1::WriteFile {
                    path_relative,
                    bytes,
                    overwrite,
                },
            ) => Self::write_local_file(root, path_relative, bytes, *overwrite),
            _ => return Err(ClientExecutorError::FilePolicyDenied),
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let failed = CapabilityEventV1::Failed {
                    request_id: call.request_id.clone(),
                    run_id: call.run_id.clone(),
                    operation: call.operation,
                    code: error.execution_code(),
                    message: error.to_string(),
                };
                self.gate
                    .complete_call(failed)
                    .map_err(ClientExecutorError::InvalidCapability)?;
                return Err(error);
            }
        };
        let event = CapabilityEventV1::Finished {
            request_id: call.request_id.clone(),
            run_id: call.run_id.clone(),
            operation: call.operation,
            result: Box::new(result),
        };
        self.gate
            .complete_call(event.clone())
            .map_err(ClientExecutorError::InvalidCapability)?;
        Ok(event)
    }

    fn read_local_file(
        root: &std::path::Path,
        relative: &str,
        max_bytes: u64,
    ) -> Result<CapabilityResultV1, ClientExecutorError> {
        let path = resolve_local_file(root, relative, false)?;
        let file = fs::File::open(path)
            .map_err(|_| ClientExecutorError::Runtime("local file could not be read".into()))?;
        let limit = usize::try_from(max_bytes)
            .map_err(|_| ClientExecutorError::Runtime("local file read limit is invalid".into()))?;
        let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| ClientExecutorError::Runtime("local file could not be read".into()))?;
        let eof = bytes.len() <= limit;
        if !eof {
            bytes.truncate(limit);
        }
        Ok(CapabilityResultV1::ReadFile { bytes, eof })
    }

    #[allow(clippy::if_not_else)]
    fn write_local_file(
        root: &std::path::Path,
        relative: &str,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<CapabilityResultV1, ClientExecutorError> {
        let path = resolve_local_file(root, relative, true)?;
        if path.exists() && !overwrite {
            return Err(ClientExecutorError::Runtime(
                "local file already exists".into(),
            ));
        }
        if !overwrite {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|_| {
                    ClientExecutorError::Runtime("local file could not be written".into())
                })?;
            std::io::Write::write_all(&mut file, bytes).map_err(|_| {
                ClientExecutorError::Runtime("local file could not be written".into())
            })?;
        } else {
            let parent = path
                .parent()
                .ok_or_else(|| ClientExecutorError::Runtime("local file path is invalid".into()))?;
            let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| {
                ClientExecutorError::Runtime("local file could not be written".into())
            })?;
            std::io::Write::write_all(&mut temp, bytes).map_err(|_| {
                ClientExecutorError::Runtime("local file could not be written".into())
            })?;
            if let Err(error) = temp.persist(&path) {
                // Windows rename does not replace an existing directory entry.
                // Remove only the already-validated regular target, then retry
                // the same-directory rename; Unix remains atomic on the first
                // path and hard links keep their old inode.
                let temp = error.file;
                fs::remove_file(&path).map_err(|_| {
                    ClientExecutorError::Runtime("local file could not be written".into())
                })?;
                temp.persist(&path).map_err(|_| {
                    ClientExecutorError::Runtime("local file could not be written".into())
                })?;
            }
        }
        Ok(CapabilityResultV1::WriteFile {
            bytes_written: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        })
    }

    /// Execute one request, collecting the bounded streaming events.
    ///
    /// # Errors
    /// Returns a planning error before a child is created. Runtime failures
    /// are represented by one terminal `Failed` event.
    pub fn execute(
        &mut self,
        request: &ExecuteRequestV1,
        timeout: Duration,
    ) -> Result<Vec<ExecutionEventV1>, ClientExecutorError> {
        let mut events = Vec::new();
        self.execute_streaming(request, timeout, &AtomicBool::new(false), |event| {
            events.push(event);
            true
        })?;
        Ok(events)
    }

    /// Execute one admitted request and publish events as output arrives.
    ///
    /// Run this blocking method on a worker thread. `timeout` is a local ceiling
    /// and is always clamped to the request's validated timeout. A set
    /// `cancelled` flag or a callback returning false stops execution and kills
    /// the owned child best-effort; cancellation cannot undo completed effects.
    /// No further callbacks occur after the callback returns false.
    ///
    /// Cancellation is checked between reads (at most 20 ms apart) and
    /// callbacks. The caller must keep the callback bounded, including when a
    /// bounded event queue is full. The existing PTY API cannot interrupt a
    /// blocking reader directly; dropping its master and receiver releases it
    /// when the backend closes the read handle. We never wait indefinitely for
    /// that reader thread to exit.
    ///
    /// # Errors
    /// Returns a planning error before a child is created. Runtime failures
    /// are reported as bounded, redacted terminal events. The request remains
    /// completed in the local gate even when its event consumer disconnected.
    pub fn execute_streaming(
        &mut self,
        request: &ExecuteRequestV1,
        timeout: Duration,
        cancelled: &AtomicBool,
        mut emit: impl FnMut(ExecutionEventV1) -> bool,
    ) -> Result<(), ClientExecutorError> {
        let plan = self.plan(request)?;
        let timeout = timeout.min(Duration::from_millis(request.timeout_ms));
        let mut consumer_open = true;
        let mut publish = |event| {
            if consumer_open {
                consumer_open = emit(event);
            }
            consumer_open
        };
        let terminal = execute_plan_streaming(&plan, request, timeout, cancelled, &mut publish);
        self.complete_event(terminal.clone());
        let _ = publish(terminal);
        Ok(())
    }

    /// Turn a request-side policy/planning error into a terminal wire event.
    ///
    /// A request can be admitted before resolving its local working directory.
    /// Completing the gate here prevents that failed request from remaining an
    /// indefinitely accepted tombstone while still keeping the failure detail
    /// bounded and free of client-only target information.
    pub fn failure_event(
        &mut self,
        request: &ExecuteRequestV1,
        error: &ClientExecutorError,
    ) -> ExecutionEventV1 {
        let event = ExecutionEventV1::Failed {
            request_id: request.request_id.clone(),
            run_id: request.run_id.clone(),
            code: error.execution_code(),
            message: error.to_string(),
        };
        self.complete_event(event.clone());
        event
    }

    fn complete_event(&mut self, event: muxdock_share_proto::execution::ExecutionEventV1) {
        let _ = self.gate.complete(event);
    }
}

impl ClientExecutorError {
    fn execution_code(&self) -> ExecutionErrorCodeV1 {
        match self {
            Self::InvalidCapability(error) => match error {
                BridgeStateError::CapabilityDenied => ExecutionErrorCodeV1::CapabilityDenied,
                BridgeStateError::InvalidPayload
                | BridgeStateError::Capacity
                | BridgeStateError::Busy
                | BridgeStateError::Closed
                | BridgeStateError::WrongExecutor
                | BridgeStateError::WrongRequest
                | BridgeStateError::DuplicateRequest
                | BridgeStateError::RequestConflict
                | BridgeStateError::InvalidOrder
                | BridgeStateError::OutputLimit
                | BridgeStateError::OutputMismatch => ExecutionErrorCodeV1::InvalidRequest,
            },
            Self::UnknownCapability
            | Self::CapabilityKindMismatch
            | Self::PolicyDenied
            | Self::CapabilityOperationDenied
            | Self::FilePolicyDenied => ExecutionErrorCodeV1::CapabilityDenied,
            Self::PolicyInvalid
            | Self::DuplicateRequest
            | Self::Replay
            | Self::OutsideCapability
            | Self::Path(_) => ExecutionErrorCodeV1::InvalidRequest,
            Self::Runtime(_) => ExecutionErrorCodeV1::Internal,
        }
    }
}

/// Kill the owned child on every exit, including failed reader-thread creation
/// and unwinding from a caller callback. Killing is best-effort, not rollback.
struct OwnedExecutionPty(Box<dyn Pty>);

impl Drop for OwnedExecutionPty {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

#[allow(clippy::too_many_lines)] // One process lifetime owns spawn, output, cancellation and exit.
fn execute_plan_streaming(
    plan: &ClientExecutionPlan,
    request: &ExecuteRequestV1,
    timeout: Duration,
    cancelled: &AtomicBool,
    publish: &mut impl FnMut(ExecutionEventV1) -> bool,
) -> ExecutionEventV1 {
    if cancelled.load(Ordering::Acquire) {
        return failed_event(
            request,
            ExecutionErrorCodeV1::Cancelled,
            "execution cancelled",
        );
    }
    if !publish(ExecutionEventV1::Started {
        request_id: request.request_id.clone(),
        run_id: request.run_id.clone(),
    }) {
        return failed_event(
            request,
            ExecutionErrorCodeV1::Cancelled,
            "event consumer disconnected",
        );
    }
    let started_at = Instant::now();
    let mut pty = match spawn_pty(&plan.spawn, PtySize::default()) {
        Ok(pty) => OwnedExecutionPty(pty),
        Err(_) => {
            return failed_event(
                request,
                ExecutionErrorCodeV1::SpawnFailed,
                "process could not start",
            );
        }
    };
    let writer = match pty.0.try_writer() {
        Ok(writer) => Arc::new(std::sync::Mutex::new(writer)),
        Err(_) => {
            return failed_event(
                request,
                ExecutionErrorCodeV1::SpawnFailed,
                "process input is unavailable",
            );
        }
    };
    let screen = Arc::new(std::sync::Mutex::new(ScreenBuffer::new(ScreenSize {
        cols: 80,
        rows: 24,
    })));
    let reply_writer = Arc::clone(&writer);
    if let Ok(mut screen) = screen.lock() {
        screen.set_reply_writer(move |bytes| {
            if let Ok(mut writer) = reply_writer.lock() {
                let _ = writer
                    .write_all(bytes.as_bytes())
                    .and_then(|()| writer.flush());
            }
        });
    }
    let parser = VtParser::new(SharedScreen::new(screen));
    let Ok(reader) = pty.0.try_reader() else {
        return failed_event(
            request,
            ExecutionErrorCodeV1::SpawnFailed,
            "process output is unavailable",
        );
    };
    // Declare the receiver after the PTY: unwinding releases any blocked send
    // before closing the master. Do not join a ConPTY reader before that close.
    let (sender, receiver) = mpsc::sync_channel(8);
    let Ok(reader_thread) = thread::Builder::new()
        .name("muxdock-agent-bridge-reader".into())
        .spawn(move || read_pty(reader, &sender, parser))
    else {
        return failed_event(
            request,
            ExecutionErrorCodeV1::SpawnFailed,
            "process output worker could not start",
        );
    };
    let watched_exit = Arc::new(AtomicBool::new(false));
    let watched_exit_callback = Arc::clone(&watched_exit);
    let _ = pty.0.arm_exit_watcher(Box::new(move || {
        watched_exit_callback.store(true, Ordering::Release);
    }));
    let mut output = Vec::new();
    let mut next_sequence = 1_u64;
    let mut exit_code = None;
    let mut exit_observed_at = None;
    let mut reader_ended = false;
    let terminal = loop {
        if cancelled.load(Ordering::Acquire) {
            break failed_event(
                request,
                ExecutionErrorCodeV1::Cancelled,
                "execution cancelled",
            );
        }
        if let Some(code) = pty.0.exit_code() {
            exit_code = Some(code);
            exit_observed_at.get_or_insert_with(Instant::now);
        } else if watched_exit.load(Ordering::Acquire) {
            exit_observed_at.get_or_insert_with(Instant::now);
        } else {
            match pty.0.try_wait() {
                Ok(true) => {
                    exit_observed_at.get_or_insert_with(Instant::now);
                }
                Ok(false) => {}
                Err(_) => {
                    break failed_event(
                        request,
                        ExecutionErrorCodeV1::Internal,
                        "process status is unavailable",
                    );
                }
            }
        }
        if exit_observed_at.is_none() && started_at.elapsed() >= timeout {
            break failed_event(
                request,
                ExecutionErrorCodeV1::TimedOut,
                "execution timed out",
            );
        }
        if let Some(observed_at) = exit_observed_at
            && ((reader_ended && exit_code.is_some())
                || observed_at.elapsed() >= Duration::from_millis(250))
        {
            let Some(code) = exit_code else {
                break failed_event(
                    request,
                    ExecutionErrorCodeV1::Internal,
                    "process exited without an available exit status",
                );
            };
            break ExecutionEventV1::Finished {
                request_id: request.request_id.clone(),
                run_id: request.run_id.clone(),
                result: Box::new(ExecutionResultV1 {
                    termination: ExecutionTerminationV1 {
                        exit_code: Some(code),
                        signal: None,
                    },
                    stdout: output,
                    stderr: Vec::new(),
                    output_truncated: false,
                    duration_ms: u64::try_from(started_at.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                }),
            };
        }
        match receiver.recv_timeout(Duration::from_millis(20)) {
            Ok(ReaderMessage::Bytes(bytes)) => {
                if output.len().saturating_add(bytes.len()) > RESULT_OUTPUT_MAX_BYTES {
                    break failed_event(
                        request,
                        ExecutionErrorCodeV1::OutputLimit,
                        "output limit exceeded",
                    );
                }
                output.extend_from_slice(&bytes);
                if !publish(ExecutionEventV1::Output {
                    request_id: request.request_id.clone(),
                    run_id: request.run_id.clone(),
                    sequence: next_sequence,
                    stream: ExecutionOutputStreamV1::Stdout,
                    bytes,
                }) {
                    break failed_event(
                        request,
                        ExecutionErrorCodeV1::Cancelled,
                        "event consumer disconnected",
                    );
                }
                next_sequence = next_sequence.saturating_add(1);
            }
            Ok(ReaderMessage::Error) => {
                break failed_event(
                    request,
                    ExecutionErrorCodeV1::Internal,
                    "process output could not be read",
                );
            }
            Ok(ReaderMessage::End) => reader_ended = true,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                reader_ended = true;
                thread::sleep(Duration::from_millis(20));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    // The receiver must close before killing/dropping the master, so the
    // reader can never remain stuck sending into a full queue during cleanup.
    drop(receiver);
    drop(writer);
    drop(pty);
    if reader_thread.is_finished() {
        let _ = reader_thread.join();
    }
    terminal
}

const RESULT_OUTPUT_MAX_BYTES: usize = muxdock_share_proto::execution::RESULT_OUTPUT_MAX_BYTES;

enum ReaderMessage {
    Bytes(Vec<u8>),
    Error,
    End,
}

fn read_pty(
    mut reader: Box<dyn Read + Send>,
    sender: &mpsc::SyncSender<ReaderMessage>,
    mut parser: VtParser<SharedScreen>,
) {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let _ = sender.send(ReaderMessage::End);
                return;
            }
            Ok(count) => {
                parser.feed(&buffer[..count]);
                if sender
                    .send(ReaderMessage::Bytes(buffer[..count].to_vec()))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => {
                let _ = sender.send(ReaderMessage::Error);
                return;
            }
        }
    }
}

fn failed_event(
    request: &ExecuteRequestV1,
    code: muxdock_share_proto::execution::ExecutionErrorCodeV1,
    detail: &'static str,
) -> muxdock_share_proto::execution::ExecutionEventV1 {
    muxdock_share_proto::execution::ExecutionEventV1::Failed {
        request_id: request.request_id.clone(),
        run_id: request.run_id.clone(),
        code,
        message: detail.to_owned(),
    }
}

fn resolve_local_cwd(
    root: &std::path::Path,
    relative: &str,
) -> Result<PathBuf, ClientExecutorError> {
    let candidate = root.join(relative);
    let resolved = canonical_directory(candidate)?;
    if resolved.starts_with(root) {
        Ok(resolved)
    } else {
        Err(ClientExecutorError::OutsideCapability)
    }
}

fn canonical_directory(path: impl Into<PathBuf>) -> Result<PathBuf, ClientExecutorError> {
    let root = std::fs::canonicalize(path.into()).map_err(ClientExecutorError::Path)?;
    if !root.is_dir() {
        return Err(ClientExecutorError::Path(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            "Client workspace must be a directory",
        )));
    }
    Ok(root)
}

fn resolve_local_file(
    root: &std::path::Path,
    relative: &str,
    for_write: bool,
) -> Result<PathBuf, ClientExecutorError> {
    let candidate = root.join(relative);
    let present = fs::symlink_metadata(&candidate).is_ok();
    if present {
        let metadata = fs::symlink_metadata(&candidate).map_err(ClientExecutorError::Path)?;
        if metadata.file_type().is_symlink() {
            return Err(ClientExecutorError::OutsideCapability);
        }
        if !metadata.file_type().is_file() {
            return Err(ClientExecutorError::Runtime(
                "local file path is not a regular file".into(),
            ));
        }
    }
    let resolved = if present {
        std::fs::canonicalize(&candidate).map_err(ClientExecutorError::Path)?
    } else {
        let parent = candidate
            .parent()
            .ok_or_else(|| ClientExecutorError::Runtime("local file path is invalid".into()))?;
        let parent = std::fs::canonicalize(parent).map_err(ClientExecutorError::Path)?;
        if !parent.starts_with(root) {
            return Err(ClientExecutorError::OutsideCapability);
        }
        if !for_write {
            return Err(ClientExecutorError::Path(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "local file is unavailable",
            )));
        }
        parent.join(
            candidate
                .file_name()
                .ok_or_else(|| ClientExecutorError::Runtime("local file path is invalid".into()))?,
        )
    };
    if !resolved.starts_with(root) {
        return Err(ClientExecutorError::OutsideCapability);
    }
    if resolved.is_dir() {
        return Err(ClientExecutorError::Runtime(
            "local file path is a directory".into(),
        ));
    }
    Ok(resolved)
}

fn join_remote_root(root: &str, relative: &str) -> String {
    if root.is_empty() {
        relative.to_owned()
    } else if relative.is_empty() {
        root.to_owned()
    } else {
        format!("{}/{}", root.trim_end_matches('/'), relative)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::unwrap_used)]

    use super::*;
    use muxdock_core::profile::SshTarget;
    use muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION;
    use tempfile::tempdir;

    fn request(capability_id: &str, cwd_relative: &str) -> ExecuteRequestV1 {
        ExecuteRequestV1 {
            protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: "req-1".into(),
            run_id: "run-1".into(),
            capability_id: capability_id.into(),
            cwd_relative: cwd_relative.into(),
            argv: vec!["mock-echo".into(), "hello".into()],
            timeout_ms: 1_000,
        }
    }

    fn policy_for(requests: &[ExecuteRequestV1]) -> ClientExecutorPolicy {
        ClientExecutorPolicy {
            version: 1,
            commands: requests
                .iter()
                .map(|request| ClientExecutorCommandRule {
                    capability_id: request.capability_id.clone(),
                    argv: request.argv.clone(),
                    cwd_relative: request.cwd_relative.clone(),
                    max_timeout_ms: request.timeout_ms,
                })
                .collect(),
        }
    }

    #[test]
    fn local_plan_stays_under_client_selected_root() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 1_000)
                    .unwrap(),
            ],
            policy_for(&[request("workspace", "src")]),
        )
        .unwrap();
        let plan = planner.plan(&request("workspace", "src")).unwrap();
        assert_eq!(plan.spawn.program, "mock-echo");
        assert_eq!(plan.spawn.args, vec!["hello"]);
        assert_eq!(
            plan.spawn.cwd,
            Some(std::fs::canonicalize(dir.path().join("src")).unwrap())
        );
        assert!(matches!(
            planner.plan(&request("workspace", "../")),
            Err(ClientExecutorError::InvalidCapability(_))
        ));
    }

    #[test]
    fn ssh_plan_uses_client_side_alias_and_relative_remote_root() {
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![ClientExecutorCapability::ssh(
                "ssh",
                "private server",
                SshTarget {
                    host: "lan-alias".into(),
                    cwd: "/srv/app".into(),
                    ..SshTarget::default()
                },
                1_000,
            )],
            policy_for(&[request("ssh", "src")]),
        )
        .unwrap();
        let plan = planner.plan(&request("ssh", "src")).unwrap();
        assert!(plan.spawn.program.ends_with("ssh") || plan.spawn.program.ends_with("ssh.exe"));
        assert!(plan.spawn.args.iter().any(|arg| arg == "lan-alias"));
        let remote = plan.spawn.args.last().unwrap();
        assert!(remote.contains("/srv/app/src"));
        assert!(remote.contains("mock-echo"));
    }

    #[test]
    fn duplicate_requests_do_not_create_a_second_plan() {
        let dir = tempdir().unwrap();
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 1_000)
                    .unwrap(),
            ],
            policy_for(&[request("workspace", "")]),
        )
        .unwrap();
        planner.plan(&request("workspace", "")).unwrap();
        assert!(matches!(
            planner.plan(&request("workspace", "")),
            Err(ClientExecutorError::DuplicateRequest)
        ));
    }

    #[test]
    fn capability_kind_must_match_client_target_mapping() {
        let entry = ClientExecutorCapability {
            capability: ExecutionCapabilityV1 {
                capability_id: "mismatch".into(),
                kind: ExecutionCapabilityKindV1::LocalWorkspace,
                label: "mismatch".into(),
                operations: vec![muxdock_share_proto::execution::ExecutionOperationV1::Execute],
                max_timeout_ms: 1_000,
            },
            target: ClientExecutorTarget::SshTarget {
                target: SshTarget::default(),
            },
        };
        assert!(matches!(
            ClientExecutorPlanner::new(vec![entry]),
            Err(ClientExecutorError::CapabilityKindMismatch)
        ));
    }

    #[test]
    fn local_capability_rejects_a_file_as_workspace_root() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("workspace.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(matches!(
            ClientExecutorCapability::local("workspace", "workspace", file, 1_000),
            Err(ClientExecutorError::Path(_))
        ));
    }

    fn file_planner(root: &std::path::Path) -> ClientExecutorPlanner {
        let capability = ClientExecutorCapability {
            capability: ExecutionCapabilityV1 {
                capability_id: "workspace".into(),
                kind: ExecutionCapabilityKindV1::LocalWorkspace,
                label: "workspace".into(),
                operations: vec![
                    ExecutionOperationV1::ReadFile,
                    ExecutionOperationV1::WriteFile,
                ],
                max_timeout_ms: 5_000,
            },
            target: ClientExecutorTarget::LocalWorkspace {
                root: std::fs::canonicalize(root).unwrap(),
            },
        };
        ClientExecutorPlanner::new_with_policies(
            vec![capability],
            ClientExecutorPolicy::deny_all(),
            ClientExecutorFilePolicy {
                version: 1,
                files: vec![
                    ClientExecutorFileRule {
                        capability_id: "workspace".into(),
                        operation: ExecutionOperationV1::ReadFile,
                        path_relative: "note.txt".into(),
                        max_bytes: 4096,
                        allow_overwrite: false,
                        max_timeout_ms: 5_000,
                    },
                    ClientExecutorFileRule {
                        capability_id: "workspace".into(),
                        operation: ExecutionOperationV1::WriteFile,
                        path_relative: "note.txt".into(),
                        max_bytes: 4096,
                        allow_overwrite: true,
                        max_timeout_ms: 5_000,
                    },
                ],
            },
        )
        .unwrap()
    }

    #[test]
    fn local_file_read_is_bounded_and_rejects_traversal() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), b"abcdef").unwrap();
        let mut planner = file_planner(dir.path());
        let call = CapabilityCallV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: "read-1".into(),
            run_id: "run".into(),
            capability_id: "workspace".into(),
            operation: ExecutionOperationV1::ReadFile,
            args: CapabilityCallArgsV1::ReadFile {
                path_relative: "note.txt".into(),
                max_bytes: 3,
            },
            timeout_ms: 1_000,
        };
        let CapabilityEventV1::Finished { result, .. } =
            planner.execute_capability_call(&call).unwrap()
        else {
            panic!("expected file result")
        };
        assert_eq!(
            *result,
            CapabilityResultV1::ReadFile {
                bytes: b"abc".to_vec(),
                eof: false
            }
        );
        let mut traversal = call;
        traversal.request_id = "read-2".into();
        if let CapabilityCallArgsV1::ReadFile { path_relative, .. } = &mut traversal.args {
            *path_relative = "../outside.txt".into();
        }
        let traversal_result = planner.execute_capability_call(&traversal);
        assert!(
            matches!(&traversal_result, Err(ClientExecutorError::PolicyInvalid)),
            "unexpected traversal result: {traversal_result:?}"
        );
    }

    #[test]
    fn local_file_write_honors_overwrite_and_operation_advertisement() {
        let dir = tempdir().unwrap();
        let mut planner = file_planner(dir.path());
        let call = CapabilityCallV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: "write-1".into(),
            run_id: "run".into(),
            capability_id: "workspace".into(),
            operation: ExecutionOperationV1::WriteFile,
            args: CapabilityCallArgsV1::WriteFile {
                path_relative: "note.txt".into(),
                bytes: b"one".to_vec(),
                overwrite: false,
            },
            timeout_ms: 1_000,
        };
        planner.execute_capability_call(&call).unwrap();
        let mut duplicate = call.clone();
        duplicate.request_id = "write-2".into();
        assert!(matches!(
            planner.execute_capability_call(&duplicate),
            Err(ClientExecutorError::Runtime(_))
        ));
        if let CapabilityCallArgsV1::WriteFile { overwrite, .. } = &mut duplicate.args {
            *overwrite = true;
        }
        duplicate.request_id = "write-3".into();
        planner.execute_capability_call(&duplicate).unwrap();
        assert_eq!(std::fs::read(dir.path().join("note.txt")).unwrap(), b"one");

        let mut denied = duplicate;
        denied.request_id = "write-4".into();
        denied.operation = ExecutionOperationV1::Execute;
        denied.args = CapabilityCallArgsV1::Execute {
            cwd_relative: String::new(),
            argv: vec!["echo".into()],
        };
        assert!(matches!(
            planner.execute_capability_call(&denied),
            Err(ClientExecutorError::FilePolicyDenied)
        ));
    }

    #[test]
    fn file_policy_json_is_exact_and_ssh_file_access_is_not_advertised() {
        let policy = ClientExecutorFilePolicy::from_json(
            br#"{"version":1,"files":[{"capability_id":"workspace","operation":"read_file","path_relative":"notes.txt","max_bytes":4096,"allow_overwrite":false,"max_timeout_ms":5000}]}"#,
        )
        .unwrap();
        let planner = ClientExecutorPlanner::new_with_policies(
            vec![ClientExecutorCapability::ssh(
                "workspace",
                "ssh",
                SshTarget::default(),
                5_000,
            )],
            ClientExecutorPolicy::deny_all(),
            policy,
        );
        assert!(matches!(
            planner,
            Err(ClientExecutorError::CapabilityOperationDenied)
        ));
        assert!(ClientExecutorFilePolicy::from_json(
            br#"{"version":1,"files":[{"capability_id":"workspace","operation":"read_file","path_relative":"*.txt","max_bytes":1,"allow_overwrite":false,"max_timeout_ms":1}]}"#,
        )
        .is_err());
        assert!(ClientExecutorFilePolicy::from_json(
            br#"{"version":1,"files":[{"capability_id":"workspace","operation":"write_file","path_relative":"notes.txt","max_bytes":32769,"allow_overwrite":false,"max_timeout_ms":1}]}"#,
        )
        .is_err());
    }

    #[test]
    fn empty_policy_denies_without_spawning_and_capability_scope_is_exact() {
        let dir = tempdir().unwrap();
        let command = request("workspace", "");
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
            ],
            ClientExecutorPolicy::deny_all(),
        )
        .unwrap();
        assert!(matches!(
            planner.plan(&command),
            Err(ClientExecutorError::PolicyDenied)
        ));
        let mut blocked = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
            ],
            ClientExecutorPolicy::deny_all(),
        )
        .unwrap();
        assert!(matches!(
            blocked.execute(&command, Duration::from_secs(1)),
            Err(ClientExecutorError::PolicyDenied)
        ));

        let mut other = command.clone();
        other.capability_id = "other".into();
        let policy = policy_for(std::slice::from_ref(&command));
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
                ClientExecutorCapability::local("other", "other", dir.path(), 5_000).unwrap(),
            ],
            policy,
        )
        .unwrap();
        assert!(matches!(
            planner.plan(&other),
            Err(ClientExecutorError::PolicyDenied)
        ));
    }

    #[test]
    fn policy_rejects_oversized_duplicate_and_invalid_json_rules() {
        assert!(matches!(
            ClientExecutorPolicy::from_json(&vec![b'x'; POLICY_MAX_BYTES + 1]),
            Err(ClientExecutorError::PolicyInvalid)
        ));
        let duplicate = ClientExecutorPolicy {
            version: 1,
            commands: vec![
                ClientExecutorCommandRule {
                    capability_id: "workspace".into(),
                    argv: vec!["echo".into()],
                    cwd_relative: String::new(),
                    max_timeout_ms: 1_000,
                },
                ClientExecutorCommandRule {
                    capability_id: "workspace".into(),
                    argv: vec!["echo".into()],
                    cwd_relative: String::new(),
                    max_timeout_ms: 2_000,
                },
            ],
        };
        assert!(matches!(
            ClientExecutorPlanner::new_with_policy(Vec::new(), duplicate),
            Err(ClientExecutorError::PolicyInvalid)
        ));
    }

    #[test]
    fn execute_runs_a_bounded_client_owned_pty_and_returns_events() {
        let dir = tempdir().unwrap();
        #[cfg(windows)]
        let argv = vec![
            "cmd.exe".to_owned(),
            "/C".to_owned(),
            "echo hello".to_owned(),
        ];
        #[cfg(not(windows))]
        let argv = vec!["sh".to_owned(), "-c".to_owned(), "printf hello".to_owned()];
        let request = ExecuteRequestV1 {
            protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: "runtime-1".into(),
            run_id: "runtime-run".into(),
            capability_id: "workspace".into(),
            cwd_relative: String::new(),
            argv,
            timeout_ms: 5_000,
        };
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
            ],
            policy_for(std::slice::from_ref(&request)),
        )
        .unwrap();
        let events = planner.execute(&request, Duration::from_secs(5)).unwrap();
        assert!(matches!(
            events.first(),
            Some(ExecutionEventV1::Started { .. })
        ));
        let Some(ExecutionEventV1::Finished { result, .. }) = events.last() else {
            panic!("client executor did not finish")
        };
        assert_eq!(result.termination.exit_code, Some(0));
        assert!(String::from_utf8_lossy(&result.stdout).contains("hello"));
    }

    #[test]
    fn execute_streaming_preserves_started_output_finished_order_and_exit_code() {
        let dir = tempdir().unwrap();
        #[cfg(windows)]
        let argv = vec![
            "cmd.exe".to_owned(),
            "/C".to_owned(),
            "echo streamed & exit /B 7".to_owned(),
        ];
        #[cfg(not(windows))]
        let argv = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "printf streamed; exit 7".to_owned(),
        ];
        let mut request = request("workspace", "");
        request.request_id = "stream-1".into();
        request.run_id = "stream-run".into();
        request.argv = argv;
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
            ],
            policy_for(std::slice::from_ref(&request)),
        )
        .unwrap();
        let mut events = Vec::new();
        planner
            .execute_streaming(
                &request,
                Duration::from_secs(5),
                &AtomicBool::new(false),
                |event| {
                    events.push(event);
                    true
                },
            )
            .unwrap();
        assert!(matches!(
            events.first(),
            Some(ExecutionEventV1::Started { .. })
        ));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ExecutionEventV1::Output { .. }))
        );
        let Some(ExecutionEventV1::Finished { result, .. }) = events.last() else {
            panic!("streaming executor did not finish")
        };
        assert_eq!(result.termination.exit_code, Some(7));
    }

    #[test]
    fn execute_uses_request_timeout_and_reports_timed_out() {
        let dir = tempdir().unwrap();
        #[cfg(windows)]
        let argv = vec![
            "cmd.exe".to_owned(),
            "/C".to_owned(),
            "ping -n 4 127.0.0.1 >NUL".to_owned(),
        ];
        #[cfg(not(windows))]
        let argv = vec!["sh".to_owned(), "-c".to_owned(), "sleep 2".to_owned()];
        let mut request = request("workspace", "");
        request.request_id = "timeout-1".into();
        request.run_id = "timeout-run".into();
        request.argv = argv;
        request.timeout_ms = 100;
        let mut planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "workspace", dir.path(), 5_000)
                    .unwrap(),
            ],
            policy_for(std::slice::from_ref(&request)),
        )
        .unwrap();
        let started = Instant::now();
        let events = planner.execute(&request, Duration::from_secs(5)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(matches!(
            events.last(),
            Some(ExecutionEventV1::Failed {
                code: ExecutionErrorCodeV1::TimedOut,
                ..
            })
        ));
    }
}
