//! Imported project context, separately versioned from the execution journal.
//! Only the host discovery port reads sources. Queries consume saved snapshots.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use muxdock_core::manager_directory::LocalDirectoryIdentity;
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace};
use muxdock_core::project_catalog::{ProjectTargetSpec, generate_catalog_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::manager_context_sources::{
    self as sources, CapturedSource, SourceDiscovery, SourcePreview, SourceRecord, SourceRoot,
    SourceState,
};
use crate::manager_receipt_directory::ReceiptDirectory;
use crate::manager_setup::VerifiedProjectCatalog;
use crate::manager_store::{MAX_LEDGER_BYTES, ManagerStoreError, write_document};
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

const CONTEXT_FOLDER: &str = "project-context-v1";
const MAX_VERSIONS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextError {
    InvalidRequest,
    Unavailable,
    NotFound,
    NotLinked,
    LocalOnly,
    StaleConfiguration,
    StaleContext,
    SourceUnavailable,
    SourceChanged,
    CatalogChanged,
    ScopeChanged,
    TooLarge,
    Busy,
    TicketExpired,
}
impl ContextError {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "context_invalid_request",
            Self::Unavailable => "context_unavailable",
            Self::NotFound => "context_not_found",
            Self::NotLinked => "context_not_linked",
            Self::LocalOnly => "context_local_only",
            Self::StaleConfiguration => "stale_configuration",
            Self::StaleContext => "context_stale_revision",
            Self::SourceUnavailable => "context_source_unavailable",
            Self::SourceChanged => "context_source_changed",
            Self::CatalogChanged => "catalog_changed",
            Self::ScopeChanged => "scope_changed",
            Self::TooLarge => "context_too_large",
            Self::Busy => "busy",
            Self::TicketExpired => "context_ticket_expired",
        }
    }
}
impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for ContextError {}
type Result<T> = std::result::Result<T, ContextError>;
impl From<ManagerStoreError> for ContextError {
    fn from(error: ManagerStoreError) -> Self {
        match error {
            ManagerStoreError::Busy => Self::Busy,
            ManagerStoreError::TooLarge => Self::TooLarge,
            _ => Self::Unavailable,
        }
    }
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(result, "{byte:02x}");
    }
    result
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: u32,
    manager_id: ManagerId,
    record_path: PathBuf,
    project_id: String,
    directory: LocalDirectoryIdentity,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportVersion {
    revision: u64,
    request_id: String,
    imported_at_ms: u64,
    roots: Vec<SourceRoot>,
    sources: Vec<SourceRecord>,
    discovery_limited: bool,
    include_project_sources: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextDocument {
    binding: Binding,
    versions: Vec<ImportVersion>,
    contents: BTreeMap<String, String>,
}
impl ContextDocument {
    fn revision(&self) -> u64 {
        self.versions.last().map_or(0, |v| v.revision)
    }
    fn validate(&self, binding: &Binding) -> Result<()> {
        if &self.binding != binding
            || self.versions.is_empty()
            || self.versions.len() > MAX_VERSIONS
        {
            return Err(ContextError::Unavailable);
        }
        let mut ids = BTreeSet::new();
        let mut referenced = BTreeSet::new();
        for (index, version) in self.versions.iter().enumerate() {
            if version.revision != index as u64 + 1
                || !valid_id(&version.request_id)
                || !ids.insert(&version.request_id)
                || version.roots.is_empty()
                || version.roots.len() > 5
                || version.sources.is_empty()
                || version.sources.len() > sources::MAX_SOURCES
            {
                return Err(ContextError::Unavailable);
            }
            for (index, root) in version.roots.iter().enumerate() {
                if !root.path.is_absolute()
                    || root.path.to_str() != Some(root.identity.canonical_at_claim.as_str())
                    || root.kind != if index == 0 { "project" } else { "selected" }
                {
                    return Err(ContextError::Unavailable);
                }
            }
            let mut source_ids = BTreeSet::new();
            let mut size = 0;
            for source in &version.sources {
                if source.id.len() != 64
                    || !source.id.bytes().all(|b| b.is_ascii_hexdigit())
                    || !source_ids.insert(&source.id)
                    || !sources::safe_relative(&source.path)
                    || source.root >= version.roots.len()
                {
                    return Err(ContextError::Unavailable);
                }
                if source.state == SourceState::Imported {
                    let hash = source.hash.as_ref().ok_or(ContextError::Unavailable)?;
                    let content = self.contents.get(hash).ok_or(ContextError::Unavailable)?;
                    if digest(content.as_bytes()) != *hash
                        || source.bytes != content.len()
                        || content.len() > sources::MAX_SOURCE_BYTES
                    {
                        return Err(ContextError::Unavailable);
                    }
                    size += content.len();
                    referenced.insert(hash);
                } else if source.hash.is_some() {
                    return Err(ContextError::Unavailable);
                }
            }
            if size > sources::MAX_IMPORT_BYTES {
                return Err(ContextError::Unavailable);
            }
        }
        if self.contents.keys().any(|hash| !referenced.contains(hash)) {
            return Err(ContextError::Unavailable);
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct SourceLocation {
    pub kind: String,
    pub path: PathBuf,
}
impl From<&SourceRoot> for SourceLocation {
    fn from(root: &SourceRoot) -> Self {
        Self {
            kind: root.kind.clone(),
            path: root.path.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct DiscoveryPreview {
    pub ticket: String,
    pub project_id: String,
    pub context_revision: u64,
    pub roots: Vec<SourceLocation>,
    pub sources: Vec<SourcePreview>,
    pub limited: bool,
    pub include_project_sources: bool,
    pub max_import_bytes: usize,
}
/// Created only by reading the named, linked Local project's catalog/source roots.
#[derive(Debug, Clone)]
pub struct PreparedContextImport {
    preview: DiscoveryPreview,
    record_path: PathBuf,
    manager_id: ManagerId,
    configuration_revision: u64,
    catalog: VerifiedProjectCatalog,
    discovery: SourceDiscovery,
}
impl PreparedContextImport {
    #[must_use]
    pub fn preview(&self) -> &DiscoveryPreview {
        &self.preview
    }
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImportOutcome {
    pub project_id: String,
    pub context_revision: u64,
    pub historical: bool,
    pub imported: usize,
    pub unavailable: usize,
}
impl ImportOutcome {
    fn from_version(project: &str, version: &ImportVersion, historical: bool) -> Self {
        let imported = version
            .sources
            .iter()
            .filter(|s| s.state == SourceState::Imported)
            .count();
        Self {
            project_id: project.to_owned(),
            context_revision: version.revision,
            historical,
            imported,
            unavailable: version.sources.len() - imported,
        }
    }
}

struct Storage {
    owner: Arc<ReceiptDirectory>,
    record_directory: Arc<ReceiptDirectory>,
    marker: String,
    binding: Binding,
}
impl Storage {
    fn open(
        store: &FileManagerWorkspaces,
        saved: &ManagerWorkspace,
        project: &str,
    ) -> Result<Self> {
        if !saved.projects().contains_key(project) {
            return Err(ContextError::NotLinked);
        }
        let canonical_store = FileManagerWorkspaces::at(
            std::fs::canonicalize(store.root()).map_err(|_| ContextError::Unavailable)?,
        );
        let record_path = canonical_store
            .read_record_path(saved.id())
            .map_err(ContextError::from)?;
        let owner = ReceiptDirectory::capture(&saved.settings().workspace)
            .map_err(|_| ContextError::Unavailable)?;
        let record_directory =
            ReceiptDirectory::capture(record_path.parent().ok_or(ContextError::Unavailable)?)
                .map_err(|_| ContextError::Unavailable)?;
        let binding = Binding {
            version: 1,
            manager_id: saved.id().clone(),
            record_path,
            project_id: project.to_owned(),
            directory: owner.identity().clone(),
        };
        let marker = format!(
            ".{}-context-{}.registered",
            saved.id().as_str(),
            digest(project.as_bytes())
        );
        Ok(Self {
            owner,
            record_directory,
            marker,
            binding,
        })
    }
    fn name(&self) -> String {
        format!(
            "project-{}.json",
            digest(self.binding.project_id.as_bytes())
        )
    }
    fn folder(&self, create: bool) -> Result<Option<Arc<ReceiptDirectory>>> {
        let mut current = Arc::clone(&self.owner);
        for part in [".muxdock", CONTEXT_FOLDER] {
            current = match current.child(part.as_ref()) {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => current
                    .create_child(part.as_ref())
                    .map_err(|_| ContextError::Unavailable)?,
                Err(_) => return Err(ContextError::Unavailable),
            };
        }
        Ok(Some(current))
    }
    fn load(&self) -> Result<Option<ContextDocument>> {
        let marker = self
            .record_directory
            .read_shared_source(&self.marker, MAX_LEDGER_BYTES)
            .map_err(|_| ContextError::Unavailable)?;
        let document = match self.folder(false)? {
            Some(folder) => folder
                .read_shared_source(&self.name(), MAX_LEDGER_BYTES)
                .map_err(|_| ContextError::Unavailable)?,
            None => None,
        };
        match (marker, document) {
            (None, None) => Ok(None),
            (Some(marker), Some(document)) => {
                let marker: Binding =
                    serde_json::from_slice(&marker).map_err(|_| ContextError::Unavailable)?;
                if marker != self.binding {
                    return Err(ContextError::ScopeChanged);
                }
                let document: ContextDocument =
                    serde_json::from_slice(&document).map_err(|_| ContextError::Unavailable)?;
                document.validate(&self.binding)?;
                Ok(Some(document))
            }
            _ => Err(ContextError::Unavailable),
        }
    }
    fn save(
        &self,
        document: &ContextDocument,
        fresh: bool,
        locked: &LockedManagerWorkspace,
    ) -> Result<()> {
        self.save_with(document, fresh, locked, |path, value| {
            write_document(path, value, false).map_err(ContextError::from)
        })
    }
    fn save_with(
        &self,
        document: &ContextDocument,
        fresh: bool,
        locked: &LockedManagerWorkspace,
        write: impl FnOnce(&Path, &ContextDocument) -> Result<()>,
    ) -> Result<()> {
        document.validate(&self.binding)?;
        let encoded = serde_json::to_vec(document).map_err(|_| ContextError::TooLarge)?;
        if encoded.len() > MAX_LEDGER_BYTES {
            return Err(ContextError::TooLarge);
        }
        self.owner
            .revalidate()
            .map_err(|_| ContextError::ScopeChanged)?;
        locked.revalidate_location().map_err(ContextError::from)?;
        let folder = self.folder(true)?.ok_or(ContextError::Unavailable)?;
        if fresh {
            write_document(
                &self.record_directory.path().join(&self.marker),
                &self.binding,
                true,
            )
            .map_err(ContextError::from)?;
        }
        folder
            .revalidate()
            .map_err(|_| ContextError::ScopeChanged)?;
        self.record_directory
            .revalidate()
            .map_err(|_| ContextError::ScopeChanged)?;
        locked.revalidate_location().map_err(ContextError::from)?;
        write(&folder.path().join(self.name()), document)
    }
}

pub fn discover(
    store: &FileManagerWorkspaces,
    manager_id: &ManagerId,
    project: &str,
    expected_configuration_revision: u64,
    catalog: &VerifiedProjectCatalog,
    additional_roots: Option<Vec<PathBuf>>,
    include_project_sources: Option<bool>,
) -> Result<PreparedContextImport> {
    let locked = store.locked(manager_id).map_err(ContextError::from)?;
    let saved = locked.snapshot();
    if saved.revision() != expected_configuration_revision {
        return Err(ContextError::StaleConfiguration);
    }
    catalog
        .revalidate()
        .map_err(|_| ContextError::CatalogChanged)?;
    let project_spec = catalog
        .catalog()
        .projects
        .iter()
        .find(|p| p.id == project)
        .ok_or(ContextError::NotFound)?;
    if project_spec.target != ProjectTargetSpec::Local {
        return Err(ContextError::LocalOnly);
    }
    let storage = Storage::open(store, saved, project)?;
    let previous = storage.load()?;
    let latest = previous.as_ref().and_then(|d| d.versions.last());
    let include_project_sources =
        include_project_sources.unwrap_or_else(|| latest.is_none_or(|v| v.include_project_sources));
    let additions = additional_roots.unwrap_or_else(|| {
        latest.map_or_else(Vec::new, |v| {
            v.roots.iter().skip(1).map(|r| r.path.clone()).collect()
        })
    });
    // Old extra-root records are carried only when root ordering is unchanged.
    // Project-relative sources remain attributable after an explicit catalog move.
    let old_sources: Vec<_> = latest.map_or_else(Vec::new, |v| {
        v.sources
            .iter()
            .filter(|s| {
                s.root == 0
                    || v.roots.get(s.root).is_some_and(|r| {
                        additions.get(s.root - 1).is_some_and(|path| {
                            std::fs::canonicalize(path).is_ok_and(|current| current == r.path)
                        })
                    })
            })
            .cloned()
            .collect()
    });
    let discovery = sources::discover(
        Path::new(&project_spec.path),
        &additions,
        &old_sources,
        include_project_sources,
    )?;
    catalog
        .revalidate()
        .map_err(|_| ContextError::CatalogChanged)?;
    locked.revalidate_location().map_err(ContextError::from)?;
    let preview_sources = discovery
        .files
        .iter()
        .map(|s| {
            let previous = latest.and_then(|v| v.sources.iter().find(|old| old.id == s.record.id));
            let change = match previous {
                None => "new",
                Some(old) if old == &s.record => "unchanged",
                Some(_) => "changed",
            };
            SourcePreview {
                source: s.record.clone(),
                change,
                preview: s
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(180)
                    .collect(),
            }
        })
        .collect();
    let preview = DiscoveryPreview {
        ticket: generate_catalog_id("context-preview"),
        project_id: project.to_owned(),
        context_revision: previous.as_ref().map_or(0, ContextDocument::revision),
        roots: discovery.roots.iter().map(SourceLocation::from).collect(),
        sources: preview_sources,
        limited: discovery.limited,
        include_project_sources,
        max_import_bytes: sources::MAX_IMPORT_BYTES,
    };
    Ok(PreparedContextImport {
        preview,
        record_path: locked.record_path().to_owned(),
        manager_id: manager_id.clone(),
        configuration_revision: saved.revision(),
        catalog: catalog.clone(),
        discovery,
    })
}

pub fn import(
    store: &FileManagerWorkspaces,
    manager_id: &ManagerId,
    project: &str,
    request_id: &str,
    expected_context_revision: u64,
    prepared: Option<&PreparedContextImport>,
    source_ids: &[String],
) -> Result<ImportOutcome> {
    if !valid_id(request_id) {
        return Err(ContextError::InvalidRequest);
    }
    let locked = store.locked(manager_id).map_err(ContextError::from)?;
    let storage = Storage::open(store, locked.snapshot(), project)?;
    let existing = storage.load()?;
    if let Some(version) = existing
        .as_ref()
        .and_then(|d| d.versions.iter().find(|v| v.request_id == request_id))
    {
        return Ok(ImportOutcome::from_version(project, version, true));
    }
    let prepared = prepared.ok_or(ContextError::TicketExpired)?;
    if &prepared.manager_id != manager_id
        || prepared.preview.project_id != project
        || prepared.record_path != locked.record_path()
    {
        return Err(ContextError::ScopeChanged);
    }
    if prepared.configuration_revision != locked.snapshot().revision() {
        return Err(ContextError::StaleConfiguration);
    }
    let actual = existing.as_ref().map_or(0, ContextDocument::revision);
    if actual != expected_context_revision || prepared.preview.context_revision != actual {
        return Err(ContextError::StaleContext);
    }
    if source_ids.is_empty() || source_ids.len() > sources::MAX_SOURCES {
        return Err(ContextError::InvalidRequest);
    }
    let unique: BTreeSet<_> = source_ids.iter().collect();
    if unique.len() != source_ids.len() {
        return Err(ContextError::InvalidRequest);
    }
    let selected = source_ids
        .iter()
        .map(|id| {
            prepared
                .discovery
                .files
                .iter()
                .find(|s| &s.record.id == id)
                .cloned()
                .ok_or(ContextError::InvalidRequest)
        })
        .collect::<Result<Vec<CapturedSource>>>()?;
    if selected
        .iter()
        .filter_map(|s| s.content.as_ref())
        .map(String::len)
        .sum::<usize>()
        > sources::MAX_IMPORT_BYTES
    {
        return Err(ContextError::TooLarge);
    }
    prepared
        .catalog
        .revalidate()
        .map_err(|_| ContextError::CatalogChanged)?;
    sources::revalidate(&prepared.discovery, &selected)?;
    let fresh = existing.is_none();
    let mut document = existing.unwrap_or_else(|| ContextDocument {
        binding: storage.binding.clone(),
        versions: Vec::new(),
        contents: BTreeMap::new(),
    });
    if document.versions.len() == MAX_VERSIONS {
        return Err(ContextError::TooLarge);
    }
    for s in &selected {
        if let (Some(hash), Some(content)) = (&s.record.hash, &s.content) {
            document.contents.insert(hash.clone(), content.clone());
        }
    }
    let imported_at_ms = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ContextError::Unavailable)?
            .as_millis(),
    )
    .map_err(|_| ContextError::Unavailable)?;
    let version = ImportVersion {
        revision: actual + 1,
        request_id: request_id.to_owned(),
        imported_at_ms,
        roots: prepared.discovery.roots.clone(),
        sources: selected.into_iter().map(|s| s.record).collect(),
        discovery_limited: prepared.discovery.limited,
        include_project_sources: prepared.preview.include_project_sources,
    };
    let outcome = ImportOutcome::from_version(project, &version, false);
    document.versions.push(version);
    prepared
        .catalog
        .revalidate()
        .map_err(|_| ContextError::CatalogChanged)?;
    storage.save(&document, fresh, &locked)?;
    Ok(outcome)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContextQuery {
    Sources {
        revision: Option<u64>,
    },
    Source {
        revision: u64,
        source_id: String,
    },
    Search {
        revision: u64,
        query: String,
        #[serde(default = "default_limit")]
        limit: usize,
    },
}
fn default_limit() -> usize {
    16
}
/// Reads only imported bytes, never current source files. Caller supplies a saved
/// Manager snapshot and retains its normal fixed scope and response bounds.
pub(crate) fn read(
    store: &FileManagerWorkspaces,
    saved: &ManagerWorkspace,
    project: &str,
    query: ContextQuery,
) -> Result<Value> {
    let storage = Storage::open(store, saved, project)?;
    let document = storage.load()?;
    let requested = match &query {
        ContextQuery::Sources { revision } => *revision,
        ContextQuery::Source { revision, .. } | ContextQuery::Search { revision, .. } => {
            Some(*revision)
        }
    };
    if requested == Some(0) {
        return Err(ContextError::InvalidRequest);
    }
    let Some(document) = document else {
        return if matches!(query, ContextQuery::Sources { revision: None }) {
            Ok(
                json!({"project_id":project,"context_revision":0,"sources":[],"versions":[],"snapshot_only":true}),
            )
        } else {
            Err(ContextError::NotFound)
        };
    };
    let revision = requested.unwrap_or_else(|| document.revision());
    let version = document
        .versions
        .iter()
        .find(|v| v.revision == revision)
        .ok_or(ContextError::NotFound)?;
    match query {
        ContextQuery::Sources { .. } => Ok(
            json!({"project_id":project,"context_revision":version.revision,"latest_revision":document.revision(),"imported_at_ms":version.imported_at_ms,"sources":version.sources,"roots":version.roots.iter().map(SourceLocation::from).collect::<Vec<_>>(),"versions":document.versions.iter().map(|v|json!({"revision":v.revision,"imported_at_ms":v.imported_at_ms})).collect::<Vec<_>>(),"discovery_limited":version.discovery_limited,"include_project_sources":version.include_project_sources,"snapshot_only":true}),
        ),
        ContextQuery::Source { source_id, .. } => {
            let source = version
                .sources
                .iter()
                .find(|s| s.id == source_id)
                .ok_or(ContextError::NotFound)?;
            Ok(
                json!({"project_id":project,"context_revision":revision,"source":source,"root":version.roots[source.root].path,"content":source.hash.as_ref().and_then(|h|document.contents.get(h)),"snapshot_only":true}),
            )
        }
        ContextQuery::Search { query, limit, .. } => search(&document, version, &query, limit),
    }
}
fn search(
    document: &ContextDocument,
    version: &ImportVersion,
    query: &str,
    limit: usize,
) -> Result<Value> {
    if query.trim().is_empty() || query.len() > 256 || !(1..=32).contains(&limit) {
        return Err(ContextError::InvalidRequest);
    }
    let lower = query.to_lowercase();
    let terms: Vec<_> = lower.split_whitespace().collect();
    if terms.len() > 16 {
        return Err(ContextError::InvalidRequest);
    }
    let mut results = Vec::new();
    let mut matches = 0;
    for source in &version.sources {
        let Some(content) = source.hash.as_ref().and_then(|h| document.contents.get(h)) else {
            continue;
        };
        let mut excerpt = None;
        for (index, line) in content.lines().enumerate() {
            let normalized = line.to_lowercase();
            if terms.iter().all(|term| normalized.contains(term)) {
                excerpt = Some((index + 1, line.chars().take(240).collect::<String>()));
                break;
            }
        }
        if let Some((line, excerpt)) = excerpt {
            matches += 1;
            if results.len() < limit {
                results.push(json!({"source_id":source.id,"path":source.path,"root":version.roots[source.root].path,"hash":source.hash,"line":line,"excerpt":excerpt}));
            }
        }
    }
    Ok(
        json!({"project_id":document.binding.project_id,"context_revision":version.revision,"results":results,"total_matches":matches,"truncated":matches>limit,"snapshot_only":true}),
    )
}

/// A bounded read of already imported content for host task assembly. No live
/// source scan, directory creation or source permission is implied by this data.
pub(crate) struct ExecutionContextSnapshot {
    pub revision: u64,
    pub imported_at_ms: Option<u64>,
    pub discovery_limited: bool,
    pub sources: Vec<ExecutionSourceSnapshot>,
}
pub(crate) struct ExecutionSourceSnapshot {
    pub record: SourceRecord,
    pub root: PathBuf,
    pub content: Option<String>,
}
pub(crate) fn execution_snapshot(
    store: &FileManagerWorkspaces,
    saved: &ManagerWorkspace,
    project: &str,
) -> Result<ExecutionContextSnapshot> {
    let storage = Storage::open(store, saved, project)?;
    let document = storage.load()?;
    let result = if let Some(document) = document {
        let version = document.versions.last().ok_or(ContextError::Unavailable)?;
        ExecutionContextSnapshot {
            revision: version.revision,
            imported_at_ms: Some(version.imported_at_ms),
            discovery_limited: version.discovery_limited,
            sources: version
                .sources
                .iter()
                .map(|record| ExecutionSourceSnapshot {
                    record: record.clone(),
                    root: version.roots[record.root].path.clone(),
                    content: record
                        .hash
                        .as_ref()
                        .and_then(|hash| document.contents.get(hash))
                        .cloned(),
                })
                .collect(),
        }
    } else {
        ExecutionContextSnapshot {
            revision: 0,
            imported_at_ms: None,
            discovery_limited: false,
            sources: Vec::new(),
        }
    };
    storage
        .owner
        .revalidate()
        .map_err(|_| ContextError::ScopeChanged)?;
    storage
        .record_directory
        .revalidate()
        .map_err(|_| ContextError::ScopeChanged)?;
    Ok(result)
}

#[cfg(test)]
#[path = "manager_project_context_tests.rs"]
mod tests;
