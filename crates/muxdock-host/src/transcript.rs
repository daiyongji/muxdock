//! Session Connect transcript reads for shared-project sessions (ADR-0287).
//!
//! A desktop tab asks for its session's transcript status and byte ranges.
//! The Host derives the file from its own state and the run's configuration
//! (project path, `CLAUDE_CONFIG_DIR` / `CODEX_HOME`); it never reads a path a
//! client names. File work runs in `spawn_blocking`, so the controller task
//! only awaits it.

use crate::{
    service::{HostService, error, unavailable},
    store::read_bounded,
};
use muxdock_core::{
    MutexExt,
    agent_dock::StatusHint,
    project_view::{claude_code::read_session_manifest_from, codex, encode_project_path},
    session_connect::read_local_delta,
};
use muxdock_project_proto::api::{
    AgentStatusDto, ApiError, ApiResult, Command, ErrorCode, Tool, TranscriptReadDto,
};
use muxdock_session_runner::protocol::{RunnerConfig, RunnerDescriptor};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

/// Largest run `config.json` read; it holds the run's whole environment.
const RUN_CONFIG_MAX_BYTES: u64 = 1024 * 1024;
/// Largest runner `descriptor.json` read, as `HostService::runner` reads it.
const DESCRIPTOR_MAX_BYTES: u64 = 16 * 1024;
/// Codex rollout paths remembered at most; the cache starts over past it.
const ROLLOUT_CACHE_MAX: usize = 256;

/// Codex rollout paths by (`CODEX_HOME`, thread id). Finding one walks the
/// whole sessions tree, so each is looked up once.
#[derive(Clone, Default)]
pub struct RolloutCache(Arc<Mutex<HashMap<(PathBuf, String), PathBuf>>>);

impl RolloutCache {
    fn find(&self, home: &Path, id: &str, refresh: bool) -> Option<PathBuf> {
        let key = (home.to_path_buf(), id.to_owned());
        if !refresh && let Some(path) = self.0.lock_or_recover().get(&key) {
            return Some(path.clone());
        }
        let found = codex::find_session_file_by_id(home, id);
        let mut paths = self.0.lock_or_recover();
        match &found {
            Some(path) => {
                if paths.len() >= ROLLOUT_CACHE_MAX {
                    paths.clear();
                }
                paths.insert(key, path.clone());
            }
            None => {
                paths.remove(&key);
            }
        }
        found
    }
}

/// One transcript request, with everything the blocking reader needs.
#[derive(Clone, Debug)]
pub struct TranscriptJob {
    pub tool: Tool,
    pub session_id: String,
    /// The Host's transcript id for the session.
    pub binding: Option<String>,
    /// The id the client expects, if it named one.
    pub requested: Option<String>,
    /// `<state>/runs/<run_id>`: the run's `config.json` and `descriptor.json`.
    pub run_directory: PathBuf,
    pub offset: u64,
    pub max_bytes: u32,
}

/// What the blocking reader found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptAnswer {
    pub status: Option<AgentStatusDto>,
    pub read: TranscriptReadDto,
}

impl HostService {
    pub(crate) async fn transcript_command(
        &self,
        connection: &str,
        command: Command,
    ) -> Result<ApiResult, ApiError> {
        let Command::ReadTranscript {
            session_id,
            run_id,
            binding,
            offset,
            max_bytes,
        } = command
        else {
            return Err(error(ErrorCode::InvalidRequest, "Unexpected command"));
        };
        let record = self.session_access(connection, &session_id, &run_id, false)?;
        self.engineer(connection, &record.dto.project_id)?;
        let bound = transcript_binding(record.dto.tool, record.dto.native_session_id.as_deref());
        let input_idle_ms = self.input_idle_ms(&session_id, &run_id);
        let job = TranscriptJob {
            tool: record.dto.tool,
            session_id,
            binding: bound.clone(),
            requested: binding,
            run_directory: self.run_directory(&run_id),
            offset,
            max_bytes,
        };
        let rollouts = self.rollouts.clone();
        let answer = tokio::task::spawn_blocking(move || answer(&job, &rollouts, env_var))
            .await
            .map_err(|_| unavailable())?;
        Ok(ApiResult::Transcript {
            binding: bound,
            status: answer.status,
            input_idle_ms,
            read: answer.read,
        })
    }

    /// Remember that someone typed into `session`'s run `run` now.
    pub(crate) fn note_input(&mut self, session: &str, run: &str) {
        self.last_input
            .insert(session.to_owned(), (run.to_owned(), Instant::now()));
    }

    fn input_idle_ms(&self, session: &str, run: &str) -> Option<u64> {
        let (input_run, at) = self.last_input.get(session)?;
        (input_run == run).then(|| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX))
    }
}

/// The transcript id the Host serves for a session: Claude's session id or
/// Codex's thread id. `OpenCode` keeps no transcript file, so none.
fn transcript_binding(tool: Tool, native: Option<&str>) -> Option<String> {
    match tool {
        Tool::Claude | Tool::Codex => native.map(str::to_owned),
        Tool::OpenCode => None,
    }
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Status and range for `job`. `host_env` reads the Host's own environment,
/// the fallback after the run's.
pub fn answer(
    job: &TranscriptJob,
    rollouts: &RolloutCache,
    host_env: impl Fn(&str) -> Option<String>,
) -> TranscriptAnswer {
    let run = read_run(&job.run_directory, &job.session_id);
    let lookup = |name: &str| {
        run.as_ref()
            .ok()
            .and_then(|run| run.config.env.get(name).cloned())
            .filter(|value| !value.is_empty())
            .or_else(|| host_env(name).filter(|value| !value.is_empty()))
    };
    let status = match (&run, job.tool) {
        (Ok(run), Tool::Claude) => run
            .child_pid
            .zip(agent_dir(lookup, "CLAUDE_CONFIG_DIR", ".claude"))
            .and_then(|(pid, dir)| claude_status(&dir, pid)),
        _ => None,
    };
    let read = match (&job.binding, &job.requested) {
        (None, _) => TranscriptReadDto::Unbound,
        (Some(bound), Some(requested)) if bound != requested => TranscriptReadDto::BindingChanged,
        (Some(bound), _) => match &run {
            Err(failure) => TranscriptReadDto::failed(failure),
            Ok(run) => read_bound(job, run, bound, rollouts, lookup),
        },
    };
    TranscriptAnswer { status, read }
}

/// The parts of a run the transcript lookup needs.
struct Run {
    config: RunnerConfig,
    child_pid: Option<u32>,
}

fn read_run(directory: &Path, session: &str) -> Result<Run, String> {
    let bytes = read_bounded(&directory.join("config.json"), RUN_CONFIG_MAX_BYTES)
        .map_err(|_| "The Host cannot read this run's configuration".to_owned())?;
    let config: RunnerConfig = serde_json::from_slice(&bytes)
        .map_err(|_| "The Host cannot read this run's configuration".to_owned())?;
    if config.session_id != session {
        return Err("This run belongs to another session".to_owned());
    }
    // Before the runner publishes its descriptor there is no Agent pid yet.
    let child_pid = read_bounded(&directory.join("descriptor.json"), DESCRIPTOR_MAX_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RunnerDescriptor>(&bytes).ok())
        .filter(|descriptor| descriptor.run_id == config.run_id)
        .and_then(|descriptor| descriptor.child_pid);
    Ok(Run { config, child_pid })
}

/// `$<key>`, else `$HOME/<home_child>`, from the run's environment first.
fn agent_dir(
    lookup: impl Fn(&str) -> Option<String>,
    key: &str,
    home_child: &str,
) -> Option<PathBuf> {
    lookup(key)
        .map(PathBuf::from)
        .or_else(|| lookup("HOME").map(|home| PathBuf::from(home).join(home_child)))
}

/// Claude Code's own status in its per-process manifest.
fn claude_status(claude_dir: &Path, pid: u32) -> Option<AgentStatusDto> {
    let manifest = read_session_manifest_from(&claude_dir.join("sessions"), pid)?;
    if manifest.pid != 0 && manifest.pid != pid {
        return None;
    }
    Some(match manifest.status_hint()? {
        StatusHint::Running => AgentStatusDto::Busy,
        StatusHint::Waiting => AgentStatusDto::Waiting,
        StatusHint::Idle => AgentStatusDto::Idle,
    })
}

/// A transcript id is a provider UUID; anything that is not a plain file
/// name is refused before it reaches a path.
fn plain_file_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

fn read_bound(
    job: &TranscriptJob,
    run: &Run,
    id: &str,
    rollouts: &RolloutCache,
    lookup: impl Fn(&str) -> Option<String>,
) -> TranscriptReadDto {
    if !plain_file_name(id) {
        return TranscriptReadDto::failed("The session's transcript id is not a file name");
    }
    match job.tool {
        Tool::Claude => {
            let Some(dir) = agent_dir(&lookup, "CLAUDE_CONFIG_DIR", ".claude") else {
                return TranscriptReadDto::failed("The Host cannot find Claude Code's directory");
            };
            let path = claude_transcript_path(&dir, &run.config.project_path, id);
            read_range(&path, job.offset, job.max_bytes)
        }
        Tool::Codex => {
            let Some(home) = agent_dir(&lookup, "CODEX_HOME", ".codex") else {
                return TranscriptReadDto::failed("The Host cannot find Codex's directory");
            };
            let Some(path) = rollouts.find(&home, id, false) else {
                return TranscriptReadDto::Missing;
            };
            match read_range(&path, job.offset, job.max_bytes) {
                // A rollout Codex moved: look it up again once.
                TranscriptReadDto::Missing => rollouts
                    .find(&home, id, true)
                    .map_or(TranscriptReadDto::Missing, |path| {
                        read_range(&path, job.offset, job.max_bytes)
                    }),
                read => read,
            }
        }
        Tool::OpenCode => TranscriptReadDto::Unbound,
    }
}

/// `<claude dir>/projects/<encoded project path>/<id>.jsonl`, the file Claude
/// Code writes for a session started in `project`.
fn claude_transcript_path(claude_dir: &Path, project: &Path, id: &str) -> PathBuf {
    claude_dir
        .join("projects")
        .join(encode_project_path(&project.to_string_lossy()))
        .join(format!("{id}.jsonl"))
}

fn read_range(path: &Path, offset: u64, max_bytes: u32) -> TranscriptReadDto {
    let cap = usize::try_from(max_bytes)
        .unwrap_or(usize::MAX)
        .min(muxdock_project_proto::TRANSCRIPT_READ_MAX_BYTES);
    match read_local_delta(path, offset, cap) {
        Ok(delta) => TranscriptReadDto::bytes(delta.file_len, &delta.bytes),
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => TranscriptReadDto::Missing,
        Err(failure) => TranscriptReadDto::failed(&format!(
            "The Host could not read the transcript: {failure}"
        )),
    }
}

#[cfg(test)]
#[path = "transcript_tests.rs"]
mod tests;
