//! Local, disposable session text index. Disk IO and screen sampling run on a
//! worker; search and history import are called only from blocking tasks.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use muxdock_core::MutexExt;
use muxdock_core::project_view::{AgentTool, Project};
use muxdock_core::vt::ScreenBuffer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const TEXT_LIMIT: usize = 2 * 1024 * 1024;
const TOTAL_LIMIT: usize = 64 * 1024 * 1024;
const RECORD_LIMIT: usize = 2000;
const HISTORY_STAMP_LIMIT: usize = 4096;
const RESULT_LIMIT: usize = 80;
static NEXT_RECORD: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    pub key: String,
    pub title: String,
    pub source: String,
    pub project: Option<Project>,
    pub tool: Option<AgentTool>,
    pub session_id: Option<String>,
    pub updated_ms: i64,
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
    /// History source size/mtime stamp. Empty for sampled terminal documents.
    #[serde(default)]
    pub stamp: String,
}

impl Document {
    pub fn can_resume(&self) -> bool {
        self.project.is_some()
            && self.tool.is_some()
            && self.session_id.as_deref().is_some_and(valid_session_id)
    }

    pub fn location(&self) -> String {
        self.project.as_ref().map_or_else(
            || self.source.clone(),
            |p| format!("{} · {} · {}", self.source, target_label(&p.target), p.path),
        )
    }
}

fn target_label(target: &muxdock_core::project_view::ProjectTarget) -> String {
    use muxdock_core::project_view::ProjectTarget;
    match target {
        ProjectTarget::Local => "Local".into(),
        ProjectTarget::Wsl { distro } => format!("WSL {distro}"),
        ProjectTarget::Ssh { host, user, port } => format!("{user}@{host}:{}", port.unwrap_or(22)),
    }
}

pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn history_key(project: &Project, tool: &AgentTool, id: &str) -> String {
    let identity =
        serde_json::to_vec(&(&project.target, &project.path, tool, id)).unwrap_or_default();
    hex_digest(Sha256::digest(identity).as_slice())
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub key: String,
    pub title: String,
    pub location: String,
    pub snippet: String,
    pub can_resume: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SearchResults {
    pub hits: Vec<Hit>,
}

struct IndexedDocument {
    document: Document,
    folded: String,
}

#[derive(Default)]
struct Store {
    documents: HashMap<String, IndexedDocument>,
    dirty: HashMap<String, Document>,
    removed: Vec<String>,
    /// Keep history file stamps after their documents leave the bounded index.
    history_stamps: HashMap<String, String>,
}

struct LiveSource {
    document: Document,
    screen: Weak<Mutex<ScreenBuffer>>,
    final_screen: Option<Arc<Mutex<ScreenBuffer>>>,
    last_snapshot: String,
    last_revision: Option<u64>,
}

pub struct SessionContentCache {
    directory: Option<PathBuf>,
    store: Mutex<Store>,
    live: Mutex<HashMap<String, LiveSource>>,
    history_projects: Mutex<Vec<Project>>,
    disk: Mutex<()>,
    generation: AtomicU64,
}

impl SessionContentCache {
    pub fn new() -> Arc<Self> {
        // Unit tests never read/write the user's history or cache.
        let directory = if cfg!(test) {
            None
        } else {
            muxdock_platform::cache_dir().map(|dir| dir.join("session-content-v1"))
        };
        let cache = Self::at(directory);
        if !cfg!(test) {
            let weak = Arc::downgrade(&cache);
            std::thread::spawn(move || {
                let mut last_history = Instant::now()
                    .checked_sub(Duration::from_secs(60))
                    .expect("an Instant can subtract the bounded history cadence");
                if let Some(cache) = weak.upgrade() {
                    cache.load();
                }
                loop {
                    let Some(cache) = weak.upgrade() else { break };
                    cache.capture_live();
                    if last_history.elapsed() >= Duration::from_secs(15) {
                        let projects = cache.history_projects.lock_or_recover().clone();
                        cache.sync_local_history(&projects);
                        last_history = Instant::now();
                    }
                    cache.persist();
                    drop(cache);
                    std::thread::sleep(Duration::from_secs(2));
                }
            });
        }
        cache
    }

    fn at(directory: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            directory,
            store: Mutex::new(Store::default()),
            live: Mutex::new(HashMap::new()),
            history_projects: Mutex::new(Vec::new()),
            disk: Mutex::new(()),
            generation: AtomicU64::new(0),
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn set_projects(&self, projects: Vec<Project>) {
        *self.history_projects.lock_or_recover() = projects;
    }

    pub fn register(&self, mut document: Document, screen: &Arc<Mutex<ScreenBuffer>>) -> String {
        let sequence = NEXT_RECORD.fetch_add(1, Ordering::Relaxed);
        document.key = hex_digest(
            Sha256::digest(format!(
                "{}-{}-{sequence}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ))
            .as_slice(),
        );
        let key = document.key.clone();
        let initial = document.clone();
        self.live.lock_or_recover().insert(
            key.clone(),
            LiveSource {
                document,
                screen: Arc::downgrade(screen),
                final_screen: None,
                last_snapshot: String::new(),
                last_revision: None,
            },
        );
        self.upsert(initial, self.generation());
        key
    }

    pub fn finish(&self, key: &str, screen: &Arc<Mutex<ScreenBuffer>>) {
        if let Some(source) = self.live.lock_or_recover().get_mut(key) {
            source.final_screen = Some(Arc::clone(screen));
        }
    }

    /// Runs on the cache worker, never from update/view/PTY read.
    fn capture_live(&self) {
        let generation = self.generation();
        let mut completed = Vec::new();
        let mut documents = Vec::new();
        {
            let mut live = self.live.lock_or_recover();
            for (key, source) in live.iter_mut() {
                let screen = source
                    .final_screen
                    .clone()
                    .or_else(|| source.screen.upgrade());
                let Some(screen) = screen else {
                    completed.push(key.clone());
                    continue;
                };
                if source.final_screen.is_some() {
                    completed.push(key.clone());
                }
                let Ok(screen) = screen.try_lock() else {
                    continue;
                };
                let revision = screen.revision().visual_revision();
                if source.last_revision == Some(revision) {
                    continue;
                }
                source.last_revision = Some(revision);
                let (snapshot, clipped) = screen_text(&screen);
                drop(screen);
                if snapshot == source.last_snapshot || snapshot.trim().is_empty() {
                    continue;
                }
                // Retain a bounded history across scrollback eviction/redraw. Exact
                // snapshots are skipped; suffix/prefix overlap avoids repeated logs.
                let addition = overlap_tail(&source.last_snapshot, &snapshot);
                if !source.document.text.is_empty() {
                    source.document.text.push('\n');
                }
                source.document.text.push_str(addition);
                // Enforce the retained-text limit even when the screen sample
                // was clipped, before cloning the document for indexing.
                let trimmed = trim_text(&mut source.document.text, TEXT_LIMIT);
                source.document.truncated |= clipped || trimmed;
                source.document.updated_ms = epoch_ms();
                source.last_snapshot = snapshot;
                documents.push(source.document.clone());
            }
            for key in completed {
                live.remove(&key);
            }
        }
        for document in documents {
            self.upsert(document, generation);
        }
    }

    pub fn upsert(&self, mut document: Document, generation: u64) {
        if !safe_key(&document.key) || generation != self.generation() {
            return;
        }
        document.truncated |= trim_text(&mut document.text, TEXT_LIMIT);
        let folded = document.text.to_lowercase();
        let mut store = self.store.lock_or_recover();
        if generation != self.generation() {
            return;
        }
        let key = document.key.clone();
        let stamp = document.stamp.clone();
        store.dirty.insert(document.key.clone(), document.clone());
        store
            .documents
            .insert(document.key.clone(), IndexedDocument { document, folded });
        remember_history_stamp(&mut store.history_stamps, &key, &stamp);
        trim_store(&mut store);
        drop(store);
    }

    pub fn search(&self, query: &str) -> SearchResults {
        let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let live_keys: std::collections::HashSet<String> =
            self.live.lock_or_recover().keys().cloned().collect();
        let store = self.store.lock_or_recover();
        let mut documents: Vec<_> = store
            .documents
            .values()
            .filter(|d| !terms.is_empty() && terms.iter().all(|term| d.folded.contains(term)))
            .collect();
        documents.sort_by(|a, b| {
            b.document
                .updated_ms
                .cmp(&a.document.updated_ms)
                .then_with(|| a.document.key.cmp(&b.document.key))
        });
        let result = SearchResults {
            hits: documents
                .into_iter()
                .take(RESULT_LIMIT)
                .map(|indexed| {
                    let d = &indexed.document;
                    Hit {
                        key: d.key.clone(),
                        title: d.title.clone(),
                        location: d.location(),
                        snippet: excerpt(&d.text, query, 220),
                        can_resume: d.can_resume() || live_keys.contains(&d.key),
                    }
                })
                .collect(),
        };
        drop(store);
        result
    }

    /// Prime the configured local history before the first query. Later
    /// queries use the same index while the background worker refreshes it.
    pub fn search_with_projects(&self, projects: &[Project], query: &str) -> SearchResults {
        self.sync_local_history(projects);
        self.search(query)
    }

    pub fn read(&self, key: &str) -> Option<Document> {
        self.store
            .lock_or_recover()
            .documents
            .get(key)
            .map(|d| d.document.clone())
    }

    pub fn flush(&self) {
        self.capture_live();
        self.persist();
    }

    fn sync_local_history(&self, projects: &[Project]) {
        for project in projects {
            if !matches!(
                project.target,
                muxdock_core::project_view::ProjectTarget::Local
            ) {
                continue;
            }
            self.sync_claude_history(project);
            self.sync_codex_history(project);
            self.sync_opencode_history(project);
        }
    }

    fn sync_claude_history(&self, project: &Project) {
        let Some(root) = dirs::home_dir().map(|home| home.join(".claude/projects")) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let Some(project_dir) = entries.flatten().find_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (entry.file_type().ok()?.is_dir()
                && muxdock_core::project_view::encoded_matches_path(&name, &project.path))
            .then_some(entry.path())
        }) else {
            return;
        };
        let Ok(files) = std::fs::read_dir(project_dir) else {
            return;
        };
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = history_file_id(&path, &AgentTool::ClaudeCode) else {
                continue;
            };
            let Some(metadata) = std::fs::metadata(&path).ok() else {
                continue;
            };
            let stamp = history_file_stamp(&metadata);
            let key = history_key(project, &AgentTool::ClaudeCode, &id);
            // The cache is refreshed frequently; unchanged history must not be
            // read and parsed again just to discover the same stamp later.
            if self.document_has_stamp(&key, &stamp) {
                continue;
            }
            let Some(document) = self.read_history_file(&path, project, AgentTool::ClaudeCode)
            else {
                self.remember_history_stamp(&key, &stamp);
                continue;
            };
            self.upsert_if_changed(document);
        }
    }

    fn sync_codex_history(&self, project: &Project) {
        let Some(root) = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
            .map(|root| root.join("sessions"))
        else {
            return;
        };
        let mut stack = vec![root];
        while let Some(directory) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                    continue;
                }
                if !muxdock_core::project_view::codex::session_cwd(&path)
                    .is_some_and(|cwd| paths_equal(&cwd, &project.path))
                {
                    continue;
                }
                let Some(id) = history_file_id(&path, &AgentTool::Codex) else {
                    continue;
                };
                let Some(metadata) = std::fs::metadata(&path).ok() else {
                    continue;
                };
                let stamp = history_file_stamp(&metadata);
                let key = history_key(project, &AgentTool::Codex, &id);
                // Codex history can be gigabytes across old sessions, so the
                // metadata gate must run before read_to_string/extraction.
                if self.document_has_stamp(&key, &stamp) {
                    continue;
                }
                let Some(document) = self.read_history_file(&path, project, AgentTool::Codex)
                else {
                    self.remember_history_stamp(&key, &stamp);
                    continue;
                };
                self.upsert_if_changed(document);
            }
        }
    }

    fn sync_opencode_history(&self, project: &Project) {
        let reader = muxdock_core::project_view::OpenCodeReader::new();
        let Ok(sessions) =
            muxdock_core::project_view::SessionReader::list_sessions(&reader, &project.path)
        else {
            return;
        };
        for session in sessions {
            let key = history_key(project, &AgentTool::OpenCode, &session.id);
            let stamp = format!(
                "opencode:{}",
                session
                    .updated_at
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis())
            );
            if self.document_has_stamp(&key, &stamp) {
                continue;
            }
            let Some(text) = reader.session_content(&session.id) else {
                self.remember_history_stamp(&key, &stamp);
                continue;
            };
            let document = Document {
                key,
                title: session.title,
                source: AgentTool::OpenCode.display_name().into(),
                project: Some(project.clone()),
                tool: Some(AgentTool::OpenCode),
                session_id: Some(session.id),
                updated_ms: epoch_ms(),
                text,
                truncated: false,
                stamp,
            };
            self.upsert_if_changed(document);
        }
    }

    fn document_has_stamp(&self, key: &str, stamp: &str) -> bool {
        let store = self.store.lock_or_recover();
        store
            .history_stamps
            .get(key)
            .is_some_and(|existing| existing == stamp)
            || store
                .documents
                .get(key)
                .is_some_and(|existing| existing.document.stamp == stamp)
    }

    fn upsert_if_changed(&self, document: Document) {
        let key = document.key.clone();
        let stamp = document.stamp.clone();
        if !self.document_has_stamp(&key, &stamp) {
            self.upsert(document, self.generation());
        }
        self.remember_history_stamp(&key, &stamp);
    }

    fn remember_history_stamp(&self, key: &str, stamp: &str) {
        if stamp.is_empty() {
            return;
        }
        let mut store = self.store.lock_or_recover();
        remember_history_stamp(&mut store.history_stamps, key, stamp);
    }

    fn read_history_file(
        &self,
        path: &std::path::Path,
        project: &Project,
        tool: AgentTool,
    ) -> Option<Document> {
        let metadata = std::fs::metadata(path).ok()?;
        if metadata.len() > (TEXT_LIMIT * 8) as u64 {
            return None;
        }
        let raw = std::fs::read_to_string(path).ok()?;
        let id = match tool {
            AgentTool::ClaudeCode => path.file_stem()?.to_string_lossy().into_owned(),
            AgentTool::Codex => {
                muxdock_core::project_view::codex::codex_rollout_id(path.file_name()?.to_str()?)?
            }
            AgentTool::OpenCode => return None,
        };
        if !valid_session_id(&id) {
            return None;
        }
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_millis());
        let text = extract_dialogue_text(&raw);
        if text.trim().is_empty() {
            return None;
        }
        let title = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or(&id)
            .chars()
            .take(120)
            .collect();
        Some(Document {
            key: history_key(project, &tool, &id),
            title,
            source: tool.display_name().into(),
            project: Some(project.clone()),
            tool: Some(tool),
            session_id: Some(id),
            updated_ms: i64::try_from(modified).unwrap_or(i64::MAX),
            text,
            truncated: false,
            stamp: format!("{}:{modified}", metadata.len()),
        })
    }

    fn load(&self) {
        let _disk = self.disk.lock_or_recover();
        let generation = self.generation();
        let Some(directory) = &self.directory else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file())
                || path.extension().is_none_or(|e| e != "json")
            {
                continue;
            }
            if !entry
                .metadata()
                .is_ok_and(|m| m.len() <= (TEXT_LIMIT * 6 + 65536) as u64)
            {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path)
                && let Ok(document) = serde_json::from_slice::<Document>(&bytes)
                && path.file_stem().and_then(|s| s.to_str()) == Some(document.key.as_str())
            {
                self.upsert(document, generation);
            }
        }
    }

    fn persist(&self) {
        let Some(directory) = &self.directory else {
            return;
        };
        let _disk = self.disk.lock_or_recover();
        let (dirty, removed) = {
            let mut store = self.store.lock_or_recover();
            (
                std::mem::take(&mut store.dirty),
                std::mem::take(&mut store.removed),
            )
        };
        let result = (|| -> Result<(), String> {
            std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
            for key in &removed {
                let path = directory.join(format!("{key}.json"));
                if path.exists() {
                    std::fs::remove_file(path).map_err(|e| e.to_string())?;
                }
            }
            for (key, document) in &dirty {
                let bytes = serde_json::to_vec(document).map_err(|e| e.to_string())?;
                let temporary = directory.join(format!("{key}.tmp"));
                std::fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
                std::fs::rename(temporary, directory.join(format!("{key}.json")))
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        let mut store = self.store.lock_or_recover();
        if let Err(error) = result {
            eprintln!("[muxdock] session cache write failed: {error}");
            for (key, document) in dirty {
                if store.documents.contains_key(&key) {
                    store.dirty.entry(key).or_insert(document);
                }
            }
            store.removed.extend(removed);
        }
    }
}

fn safe_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

fn history_file_id(path: &std::path::Path, tool: &AgentTool) -> Option<String> {
    let id = match tool {
        AgentTool::ClaudeCode => path.file_stem()?.to_string_lossy().into_owned(),
        AgentTool::Codex => {
            muxdock_core::project_view::codex::codex_rollout_id(path.file_name()?.to_str()?)?
        }
        AgentTool::OpenCode => return None,
    };
    valid_session_id(&id).then_some(id)
}

fn history_file_stamp(metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis());
    format!("{}:{modified}", metadata.len())
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
fn paths_equal(left: &str, right: &str) -> bool {
    left.replace('\\', "/")
        .trim_end_matches('/')
        .eq_ignore_ascii_case(right.replace('\\', "/").trim_end_matches('/'))
}
pub fn epoch_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

fn extract_dialogue_text(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let role = value
            .pointer("/message/role")
            .or_else(|| value.pointer("/role"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let mut parts = Vec::new();
        collect_dialogue_strings(&value, &mut parts, 0);
        if parts.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        if !role.is_empty() {
            out.push_str(role);
            out.push_str(": ");
        }
        out.push_str(&parts.join(" "));
    }
    out
}

fn collect_dialogue_strings(value: &serde_json::Value, out: &mut Vec<String>, depth: usize) {
    if depth > 8 {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if matches!(
                    key.as_str(),
                    "text" | "content" | "summary" | "title" | "message"
                ) {
                    match child {
                        serde_json::Value::String(text) if !text.trim().is_empty() => {
                            out.push(text.trim().into());
                        }
                        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                            collect_dialogue_strings(child, out, depth + 1);
                        }
                        _ => {}
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_dialogue_strings(item, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn trim_text(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
    true
}

fn trim_store(store: &mut Store) {
    let mut total: usize = store
        .documents
        .values()
        .map(|d| d.document.text.len())
        .sum();
    while store.documents.len() > RECORD_LIMIT || total > TOTAL_LIMIT {
        let Some(key) = store
            .documents
            .iter()
            .min_by_key(|(_, d)| d.document.updated_ms)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some(document) = store.documents.remove(&key) {
            total -= document.document.text.len();
        }
        store.dirty.remove(&key);
        store.removed.push(key);
    }
}

fn overlap_tail<'a>(previous: &str, next: &'a str) -> &'a str {
    if let Some(tail) = next.strip_prefix(previous) {
        return tail;
    }
    // Limit overlap work to the most recent 128 logical lines.
    let mut boundaries: Vec<_> = previous.match_indices('\n').map(|(i, _)| i + 1).collect();
    boundaries.reverse();
    boundaries.truncate(128);
    boundaries.reverse();
    for start in boundaries {
        if let Some(tail) = next.strip_prefix(&previous[start..]) {
            return tail;
        }
    }
    next
}

fn excerpt(text: &str, query: &str, chars: usize) -> String {
    let folded = text.to_lowercase();
    let offset = query
        .split_whitespace()
        .filter_map(|q| folded.find(&q.to_lowercase()))
        .min()
        .unwrap_or(0);
    let mut folded_bytes = 0;
    let mut character: usize = 0;
    for ch in text.chars() {
        if folded_bytes >= offset {
            break;
        }
        folded_bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        character += 1;
    }
    let start = character.saturating_sub(chars / 4);
    let mut value: String = text.chars().skip(start).take(chars).collect();
    if start > 0 {
        value.insert(0, '…');
    }
    if text.chars().count() > start + chars {
        value.push('…');
    }
    value
}

fn remember_history_stamp(stamps: &mut HashMap<String, String>, key: &str, stamp: &str) {
    if stamp.is_empty() {
        return;
    }
    stamps.insert(key.to_owned(), stamp.to_owned());
    if stamps.len() > HISTORY_STAMP_LIMIT
        && let Some(key) = stamps.keys().next().cloned()
    {
        stamps.remove(&key);
    }
}

fn screen_text(screen: &ScreenBuffer) -> (String, bool) {
    // Keep only the bounded tail before allocating logical lines.
    let rows = screen.scrollback_rows();
    let start = rows.saturating_sub(8000);
    let mut text = String::new();
    for idx in start..rows {
        let row: String = screen
            .scrollback_row(idx)
            .iter()
            .filter(|c| c.width != 0)
            .map(|c| c.ch)
            .collect();
        if screen.scrollback_row_wrapped(idx) {
            text.push_str(&row);
        } else {
            text.push_str(row.trim_end());
            text.push('\n');
        }
    }
    for row in 0..screen.size().rows {
        text.push_str(&screen.row_text(row));
        if !screen.row_wrapped(row) {
            text.push('\n');
        }
    }
    let clipped = trim_text(&mut text, TEXT_LIMIT);
    (text, start > 0 || clipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> Arc<SessionContentCache> {
        SessionContentCache::at(None)
    }

    #[test]
    fn search_matches_full_text_and_returns_context() {
        let cache = cache();
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(
            muxdock_core::vt::ScreenSize { cols: 80, rows: 4 },
        )));
        cache.register(
            Document {
                key: String::new(),
                title: "build".into(),
                source: "Claude Code".into(),
                project: None,
                tool: Some(AgentTool::ClaudeCode),
                session_id: None,
                updated_ms: 1,
                text: "compile completed with unique failure marker".into(),
                truncated: false,
                stamp: String::new(),
            },
            &screen,
        );
        let results = cache.search("unique marker");
        assert_eq!(results.hits.len(), 1);
        assert!(results.hits[0].snippet.contains("unique"));
    }

    #[test]
    fn history_text_extracts_role_and_dialogue_fields() {
        let text = extract_dialogue_text(
            r#"{"message":{"role":"user","content":[{"text":"fix the parser"}]}}
               {"role":"assistant","content":"done"}"#,
        );
        assert!(text.contains("user: fix the parser"));
        assert!(text.contains("assistant: done"));
    }

    #[test]
    fn clipped_live_snapshots_keep_accumulated_text_bounded()
    -> Result<(), Box<dyn std::error::Error>> {
        use muxdock_core::vt::shared_screen::SharedScreen;
        use muxdock_core::vt::{ScreenSize, VtParser};

        // Exercise both reasons a sample is clipped: the 8000-row sampling
        // window and the byte limit, including multibyte terminal output.
        for (cols, line, lines) in [
            (16, "old output".to_owned(), 8004),
            (257, "🙂".repeat(128), 4200),
        ] {
            let cache = cache();
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize { cols, rows: 4 })));
            let mut parser = VtParser::new(SharedScreen::new(Arc::clone(&screen)));
            parser.feed(format!("{line}\r\n").repeat(lines).as_bytes());
            assert!(screen_text(&screen.lock_or_recover()).1);
            let key = cache.register(
                Document {
                    key: String::new(),
                    title: "long-running terminal".into(),
                    source: "Codex".into(),
                    project: None,
                    tool: Some(AgentTool::Codex),
                    session_id: None,
                    updated_ms: 1,
                    text: "x".repeat(TEXT_LIMIT),
                    truncated: false,
                    stamp: String::new(),
                },
                &screen,
            );
            for round in 0..4 {
                let marker = format!("latest-{round}🙂");
                parser.feed(format!("{marker}\r\n").as_bytes());
                cache.capture_live();
                let retained = {
                    let live = cache.live.lock_or_recover();
                    let source = live.get(&key).ok_or("live source disappeared")?;
                    assert!(source.document.text.len() <= TEXT_LIMIT);
                    assert!(source.document.truncated);
                    assert!(source.document.text.trim_end().ends_with(&marker));
                    let retained = source.document.text.clone();
                    drop(live);
                    retained
                };
                let indexed = cache.read(&key).ok_or("indexed document disappeared")?;
                assert_eq!(indexed.text, retained);
                assert!(indexed.truncated);
                assert_eq!(cache.search(&marker).hits.len(), 1);

                // A sampling tick without new output must not append again.
                cache.capture_live();
                let live = cache.live.lock_or_recover();
                assert_eq!(
                    live.get(&key)
                        .ok_or("live source disappeared")?
                        .document
                        .text,
                    retained
                );
            }
        }
        Ok(())
    }

    #[test]
    fn history_stamps_survive_document_eviction() {
        let cache = cache();
        let oldest_key = format!("{:064x}", 0);
        for i in 0..=RECORD_LIMIT {
            cache.upsert(
                Document {
                    key: format!("{i:064x}"),
                    title: String::new(),
                    source: String::new(),
                    project: None,
                    tool: None,
                    session_id: None,
                    updated_ms: i64::try_from(i).unwrap_or(i64::MAX),
                    text: "x".into(),
                    truncated: false,
                    stamp: format!("stamp-{i}"),
                },
                cache.generation(),
            );
        }
        assert!(cache.read(&oldest_key).is_none());
        assert!(cache.document_has_stamp(&oldest_key, "stamp-0"));
    }

    #[test]
    fn text_limit_keeps_utf8_boundary() {
        let mut text = "😀".repeat(16);
        assert!(trim_text(&mut text, 17));
        assert!(text.is_char_boundary(0));
        assert_eq!(text.chars().count(), 4);
    }
}
