//! Read-only observation of Codex's persisted native turn events. Configuration,
//! user hooks, notification commands and interactive permissions stay native.
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use muxdock_core::project_view::codex::{
    codex_user_prompt_text, fresh_session_rollouts, snapshot_rollout_ids,
};
use serde_json::Value;

use super::{HookServer, Scope, output, record_observation};
use crate::pty::SpawnConfig;

pub(super) struct Observer {
    home: PathBuf,
    cwd: PathBuf,
    launched_at: SystemTime,
    seen: BTreeSet<String>,
    prompt: String,
    candidates: Vec<Tail>,
    bound: Option<String>,
    finished: bool,
}
impl Observer {
    pub(super) fn new(command: &SpawnConfig, prompt: &str) -> io::Result<Self> {
        let home = command
            .env
            .get("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
            .ok_or_else(|| io::Error::other("Codex home unavailable"))?;
        let cwd = command
            .cwd
            .as_ref()
            .ok_or_else(|| io::Error::other("Codex task cwd missing"))?;
        // Resolve a relative CODEX_HOME against the child's actual working dir.
        let home = if home.is_absolute() {
            home
        } else {
            cwd.join(home)
        };
        Ok(Self {
            seen: snapshot_rollout_ids(&home),
            home,
            cwd: std::fs::canonicalize(cwd)?,
            launched_at: SystemTime::now(),
            prompt: prompt.into(),
            candidates: vec![],
            bound: None,
            finished: false,
        })
    }

    pub(super) fn start(mut self, scope: Arc<Scope>) -> io::Result<HookServer> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("orchestrator-codex-rollout".into())
            .spawn(move || {
                while !self.finished {
                    let result = self.poll().and_then(|events| {
                        for event in events {
                            record_observation(&scope, event).map_err(io::Error::other)?;
                        }
                        Ok(())
                    });
                    if let Err(error) = result {
                        scope.failed(&format!(
                            "Codex task observation unavailable: {}",
                            output::clip(&error.to_string(), 1024)
                        ));
                        break;
                    }
                    if stopping.load(Ordering::Acquire) {
                        // One final bounded read can collect already-written
                        // completion records. A held dead tab must not keep
                        // discovering unrelated future sessions indefinitely.
                        if !self.finished {
                            scope.failed("Codex 会话已结束且未收齐原任务结果，请人工核实");
                        }
                        break;
                    }
                    for _ in 0..5 {
                        if stopping.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })?;
        Ok(HookServer {
            stop,
            worker: Some(worker),
        })
    }

    fn poll(&mut self) -> io::Result<Vec<output::Observation>> {
        if self.finished {
            return Ok(vec![]);
        }
        if self.bound.is_none() {
            for candidate in fresh_session_rollouts(&self.home, self.launched_at, &self.seen) {
                if self.candidates.len() >= 64 {
                    return Err(io::Error::other(
                        "too many simultaneous Codex sessions; inspect task manually",
                    ));
                }
                let Ok(file) = File::open(&candidate.path) else {
                    continue;
                };
                self.seen.insert(candidate.session_id.clone());
                self.candidates.push(Tail {
                    file,
                    offset: 0,
                    pending: vec![],
                    tracker: TurnTracker::new(
                        candidate.session_id,
                        self.cwd.clone(),
                        self.prompt.clone(),
                    ),
                });
            }
        }
        let mut events = vec![];
        for tail in &mut self.candidates {
            if self.bound.as_ref().is_some_and(|id| id != &tail.tracker.id) {
                continue;
            }
            let observed = tail.poll();
            let observed = match observed {
                Ok(events) => events,
                Err(error) if tail.tracker.bound => return Err(error),
                Err(_) => {
                    tail.tracker.finished = true;
                    continue;
                }
            };
            if tail.tracker.bound {
                self.bound = Some(tail.tracker.id.clone());
                self.finished = tail.tracker.finished;
                events.extend(observed);
            }
        }
        self.candidates.retain(|tail| {
            !tail.tracker.finished && self.bound.as_ref().is_none_or(|id| id == &tail.tracker.id)
        });
        Ok(events)
    }
}

struct Tail {
    file: File,
    offset: u64,
    pending: Vec<u8>,
    tracker: TurnTracker,
}
impl Tail {
    fn poll(&mut self) -> io::Result<Vec<output::Observation>> {
        if self.file.metadata()?.len() < self.offset {
            return Err(io::Error::other(
                "Codex rollout was truncated; inspect task manually",
            ));
        }
        let mut buffer = vec![0_u8; 64 * 1024];
        let count = self.file.read(&mut buffer)?;
        self.offset += count as u64;
        self.pending.extend_from_slice(&buffer[..count]);
        // Retain incomplete UTF-8/JSON lines until the writer appends a newline.
        // Bound memory even for large tool output or corrupted rollout files.
        if self.pending.len() > 4 * 1024 * 1024 {
            return Err(io::Error::other(
                "Codex rollout record exceeds observation limit",
            ));
        }
        let Some(end) = self.pending.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(vec![]);
        };
        let remainder = self.pending.split_off(end + 1);
        let complete = std::mem::replace(&mut self.pending, remainder);
        let mut events = vec![];
        for line in complete
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            if self.tracker.finished {
                break;
            }
            let event: Value = serde_json::from_slice(line).map_err(io::Error::other)?;
            events.extend(self.tracker.event(&event));
        }
        Ok(events)
    }
}

struct TurnTracker {
    id: String,
    cwd: PathBuf,
    prompt: String,
    metadata_seen: bool,
    turn: Option<String>,
    bound: bool,
    finished: bool,
}
impl TurnTracker {
    fn new(id: String, cwd: PathBuf, prompt: String) -> Self {
        Self {
            id,
            cwd,
            prompt,
            metadata_seen: false,
            turn: None,
            bound: false,
            finished: false,
        }
    }
    fn fail(&mut self, reason: &str) -> Vec<output::Observation> {
        self.finished = true;
        if self.bound {
            vec![output::Observation::Error(reason.into())]
        } else {
            vec![]
        }
    }
    fn event(&mut self, event: &Value) -> Vec<output::Observation> {
        use output::Observation;
        if self.finished {
            return vec![];
        }
        let payload = &event["payload"];
        if !self.metadata_seen {
            // The immutable first line must identify a main interactive CLI
            // session, the candidate ID and the exact canonical task directory.
            self.metadata_seen = event["type"] == "session_meta"
                && payload["id"].as_str() == Some(&self.id)
                && is_interactive_cli_session(payload)
                && payload["cwd"]
                    .as_str()
                    .and_then(|cwd| std::fs::canonicalize(cwd).ok())
                    .as_ref()
                    == Some(&self.cwd);
            self.finished = !self.metadata_seen;
            return vec![];
        }
        if event["type"] == "session_meta" {
            return self.fail("Codex 会话身份发生变化，原任务结果需人工核实");
        }
        if event["type"] != "event_msg" {
            return vec![];
        }
        match payload["type"].as_str().unwrap_or_default() {
            "task_started" | "turn_started" => {
                let id = payload["turn_id"].as_str().filter(|id| !id.is_empty());
                if self.bound && id != self.turn.as_deref() {
                    return self.fail("Codex 已开始新一轮对话，原任务结果需人工核实");
                }
                self.turn = id.map(str::to_owned);
            }
            // The typed prompt is a legacy `user_message` or, in current Codex,
            // an `item_completed` whose item is a `UserMessage`. Other completed
            // items (agent messages, commands) are not prompts.
            "user_message" | "item_completed" => {
                let Some(text) = codex_user_prompt_text(event) else {
                    return vec![];
                };
                if self.bound {
                    return self.fail("用户已追加输入，原任务结果需人工核实");
                }
                if text != self.prompt || self.turn.is_none() {
                    self.finished = true;
                    return vec![];
                }
                self.bound = true;
                return vec![Observation::Session(self.id.clone()), Observation::Started];
            }
            "task_complete" | "turn_complete" if self.bound => {
                if payload["turn_id"].as_str() != self.turn.as_deref() {
                    return vec![];
                }
                let Some(report) = payload["last_agent_message"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                else {
                    return self.fail("Codex 本轮结束但未返回结果文字");
                };
                self.finished = true;
                return vec![Observation::Result {
                    report: output::clip(report, 24 * 1024),
                    failed: false,
                }];
            }
            "turn_aborted" if self.bound => {
                if payload["turn_id"]
                    .as_str()
                    .is_none_or(|id| Some(id) == self.turn.as_deref())
                {
                    return self.fail("Codex 本轮已中断，原任务结果需人工核实");
                }
            }
            "thread_rolled_back" if self.bound => {
                return self.fail("Codex 对话已回退，原任务结果需人工核实");
            }
            "error" if self.bound => return self.fail("Codex 本轮发生错误，请在终端检查详情"),
            _ => {}
        }
        vec![]
    }
}

/// Whether a `session_meta` payload is a main interactive Codex TUI session.
///
/// Codex up to 0.142 recorded these as `source: "cli"`. Current Codex runs the
/// TUI through its app-server and records `source: "vscode"` with `originator:
/// "codex-tui"`. Subagents carry an object `source` and the VS Code extension a
/// different originator, so neither is accepted.
fn is_interactive_cli_session(payload: &Value) -> bool {
    payload["source"] == "cli"
        || (payload["originator"] == "codex-tui" && payload["source"].is_string())
}

#[cfg(test)]
#[path = "manager_interactive_codex_tests.rs"]
mod tests;
