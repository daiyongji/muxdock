//! Bounded, no-follow project source discovery. Never writes source directories.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use muxdock_core::manager_directory::LocalDirectoryIdentity;
use serde::{Deserialize, Serialize};

use crate::manager_project_context::{ContextError, digest};
use crate::manager_receipt_directory::ReceiptDirectory;

pub const MAX_SOURCE_BYTES: usize = 128 * 1024;
pub const MAX_IMPORT_BYTES: usize = 512 * 1024;
pub const MAX_SOURCES: usize = 64;
const MAX_ENTRIES: usize = 2048;
const MAX_DEPTH: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRoot {
    pub kind: String,
    pub path: PathBuf,
    pub identity: LocalDirectoryIdentity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Imported,
    Missing,
    Unavailable,
    TooLarge,
    NotText,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRecord {
    pub id: String,
    pub root: usize,
    pub path: String,
    pub state: SourceState,
    pub hash: Option<String>,
    pub bytes: usize,
}
#[derive(Debug, Clone, Serialize)]
pub struct SourcePreview {
    #[serde(flatten)]
    pub source: SourceRecord,
    pub change: &'static str,
    pub preview: String,
}
#[derive(Debug, Clone)]
pub struct CapturedSource {
    pub record: SourceRecord,
    pub content: Option<String>,
}
#[derive(Debug, Clone)]
pub struct SourceDiscovery {
    pub roots: Vec<SourceRoot>,
    pub files: Vec<CapturedSource>,
    pub limited: bool,
}

pub fn discover(
    project: &Path,
    additional: &[PathBuf],
    previous: &[SourceRecord],
    include_project: bool,
) -> Result<SourceDiscovery, ContextError> {
    if additional.len() > 4 {
        return Err(ContextError::TooLarge);
    }
    let mut paths = vec![("project".to_owned(), project.to_path_buf())];
    paths.extend(
        additional
            .iter()
            .map(|p| ("selected".to_owned(), p.clone())),
    );
    let mut roots = Vec::new();
    let mut held = Vec::new();
    let mut candidates = Vec::new();
    let mut limited = false;
    let mut seen_roots = BTreeSet::new();
    for (kind, path) in paths {
        let directory =
            ReceiptDirectory::capture(&path).map_err(|_| ContextError::SourceUnavailable)?;
        if !seen_roots.insert(directory.path().to_owned()) {
            return Err(ContextError::InvalidRequest);
        }
        let index = roots.len();
        let mut names = BTreeSet::new();
        let mut entries = 0;
        if kind != "project" || include_project {
            scan(
                &directory,
                Path::new(""),
                kind == "project",
                0,
                &mut entries,
                &mut names,
                &mut limited,
            )?;
            // Keep previously selected sources ahead of newly discovered files,
            // including missing sources and files outside this scan's first page.
            for old in previous.iter().filter(|s| s.root == index) {
                if safe_relative(&old.path) {
                    names.insert(old.path.clone());
                }
            }
            for name in names {
                let is_new = !previous.iter().any(|s| s.root == index && s.path == name);
                candidates.push((is_new, index, name));
            }
        }
        roots.push(SourceRoot {
            kind,
            path: directory.path().to_owned(),
            identity: directory.identity().clone(),
        });
        held.push(directory);
    }
    candidates.sort();
    limited |= candidates.len() > MAX_SOURCES;
    let files = candidates
        .into_iter()
        .take(MAX_SOURCES)
        .map(|(_, root, path)| read_source(&held[root], root, &roots[root].kind, &path))
        .collect();
    for directory in &held {
        directory
            .revalidate()
            .map_err(|_| ContextError::SourceChanged)?;
    }
    Ok(SourceDiscovery {
        roots,
        files,
        limited,
    })
}

fn scan(
    directory: &Arc<ReceiptDirectory>,
    relative: &Path,
    project: bool,
    depth: usize,
    entries: &mut usize,
    names: &mut BTreeSet<String>,
    limited: &mut bool,
) -> Result<(), ContextError> {
    let iterator = fs::read_dir(directory.path()).map_err(|_| ContextError::SourceUnavailable)?;
    let mut children = Vec::new();
    for item in iterator {
        *entries += 1;
        if *entries > MAX_ENTRIES {
            *limited = true;
            break;
        }
        let item = item.map_err(|_| ContextError::SourceUnavailable)?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| ContextError::SourceUnavailable)?;
        children.push((
            name,
            item.file_type()
                .map_err(|_| ContextError::SourceUnavailable)?,
        ));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, kind) in children {
        let rel = relative.join(&name);
        let rel_text = rel.to_string_lossy().replace('\\', "/");
        let lower = name.to_lowercase();
        if kind.is_file() {
            let wanted = if project && depth == 0 {
                [
                    "agents.md",
                    "agents.override.md",
                    "claude.md",
                    "memory.md",
                    "readme.md",
                ]
                .contains(&lower.as_str())
            } else if project && relative == Path::new(".claude") {
                lower == "claude.md"
            } else {
                text_extension(&rel)
            };
            if wanted && safe_relative(&rel_text) {
                names.insert(rel_text);
            }
        } else if kind.is_dir() {
            if [".git", ".muxdock", "node_modules", "target", ".venv"].contains(&lower.as_str()) {
                continue;
            }
            let wanted = !project
                || depth > 0
                || ["docs", "doc", "memory", ".claude", ".agents"].contains(&lower.as_str());
            if !wanted {
                continue;
            }
            if project
                && [Path::new(".claude"), Path::new(".agents")].contains(&relative)
                && lower != "memory"
            {
                continue;
            }
            if depth == MAX_DEPTH {
                *limited = true;
                continue;
            }
            match directory.child(OsStr::new(&name)) {
                Ok(child) => scan(&child, &rel, project, depth + 1, entries, names, limited)?,
                Err(_) => *limited = true,
            }
        } else if kind.is_symlink() {
            *limited = true;
        }
        if names.len() >= MAX_SOURCES || *entries > MAX_ENTRIES {
            *limited = true;
            break;
        }
    }
    directory
        .revalidate()
        .map_err(|_| ContextError::SourceChanged)
}
fn text_extension(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ["md", "markdown", "txt"]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
    })
}
pub fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.contains(['\\', ':', '\0'])
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn source_id(kind: &str, root: &Path, relative: &str) -> String {
    let namespace = if kind == "project" {
        "project".into()
    } else {
        root.to_string_lossy().into_owned()
    };
    digest(format!("{namespace}\0{relative}").as_bytes())
}
fn read_source(
    directory: &Arc<ReceiptDirectory>,
    root: usize,
    kind: &str,
    path: &str,
) -> CapturedSource {
    let mut record = SourceRecord {
        id: source_id(kind, directory.path(), path),
        root,
        path: path.to_owned(),
        state: SourceState::Unavailable,
        hash: None,
        bytes: 0,
    };
    let read = read_relative(directory, path);
    let content = match read {
        Ok(Some(bytes)) => {
            record.bytes = bytes.len();
            match String::from_utf8(bytes) {
                Ok(text) if !text.contains('\0') => {
                    record.state = SourceState::Imported;
                    record.hash = Some(digest(text.as_bytes()));
                    Some(text)
                }
                _ => {
                    record.state = SourceState::NotText;
                    None
                }
            }
        }
        Ok(None) => {
            record.state = SourceState::Missing;
            None
        }
        Err(ContextError::TooLarge) => {
            record.state = SourceState::TooLarge;
            None
        }
        Err(_) => None,
    };
    CapturedSource { record, content }
}
fn read_relative(
    root: &Arc<ReceiptDirectory>,
    path: &str,
) -> Result<Option<Vec<u8>>, ContextError> {
    if !safe_relative(path) {
        return Err(ContextError::InvalidRequest);
    }
    let mut parts = path.split('/').peekable();
    let mut directory = Arc::clone(root);
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            directory = match directory.child(OsStr::new(part)) {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(ContextError::SourceUnavailable),
            };
        } else {
            let path = directory.path().join(part);
            if fs::symlink_metadata(path).is_ok_and(|m| m.len() > MAX_SOURCE_BYTES as u64) {
                return Err(ContextError::TooLarge);
            }
            let first = directory
                .read_shared_source(part, MAX_SOURCE_BYTES)
                .map_err(|_| ContextError::SourceUnavailable)?;
            let second = directory
                .read_shared_source(part, MAX_SOURCE_BYTES)
                .map_err(|_| ContextError::SourceUnavailable)?;
            if first != second {
                return Err(ContextError::SourceChanged);
            }
            return Ok(first);
        }
    }
    Err(ContextError::InvalidRequest)
}
pub fn revalidate(
    discovery: &SourceDiscovery,
    selected: &[CapturedSource],
) -> Result<(), ContextError> {
    let mut held = BTreeMap::new();
    for source in selected {
        let root = discovery
            .roots
            .get(source.record.root)
            .ok_or(ContextError::InvalidRequest)?;
        if let std::collections::btree_map::Entry::Vacant(entry) = held.entry(source.record.root) {
            let current =
                ReceiptDirectory::capture(&root.path).map_err(|_| ContextError::SourceChanged)?;
            if current.identity() != &root.identity {
                return Err(ContextError::SourceChanged);
            }
            entry.insert(current);
        }
        let directory = &held[&source.record.root];
        let current = read_source(
            directory,
            source.record.root,
            &root.kind,
            &source.record.path,
        );
        if current.record != source.record || current.content != source.content {
            return Err(ContextError::SourceChanged);
        }
    }
    Ok(())
}
