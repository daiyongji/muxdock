//! Private per-launch Claude HTTP hook receiver (ADR-0121).
//! It observes; it never authorizes native input or stops/accepts a Run.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId};
use muxdock_core::manager_dispatch::ControlStamp;
use muxdock_core::manager_observation::ClaudeTurnEvent;
use serde::{Deserialize, Serialize};

use crate::manager_activity::{
    ActivityStopView, AllActivityState, BackgroundTaskObservation, RegistryObservation,
    ScheduledWakeObservation, StopActivityPayload, StopAttribution,
};
use crate::manager_dispatcher::{DispatchError, DispatchTarget, InputBinding};
use crate::manager_receipts::MAX_RECEIPT_BYTES;
use crate::manager_workspace_store::FileManagerWorkspaces;

const MAX_PENDING: usize = 4;
const HEADER_LIMIT: usize = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookPayload {
    pub session_id: String,
    pub cwd: String,
    // Hooks also run in subagents. Never attribute their turn to the parent Run.
    pub agent_id: Option<String>,
    #[serde(flatten)]
    pub event: HookEvent,
    // Supplemental fields never enter the v4 rationale/journal.
    #[serde(flatten, skip_serializing)]
    pub(crate) activity: StopActivityPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "hook_event_name")]
pub enum HookEvent {
    UserPromptSubmit { prompt: String },
    Stop { stop_hook_active: bool },
}

#[derive(Clone)]
struct PendingHook {
    sequence: u64,
    control: Option<ControlStamp>,
    payload: HookPayload,
}

#[derive(Default)]
struct Queue {
    control: Option<ControlStamp>,
    pending: VecDeque<PendingHook>,
    sequence: u64,
    fault: Option<&'static str>,
    last_stop: Option<CapturedStop>,
}

#[derive(Clone)]
struct CapturedStop {
    sequence: u64,
    control: Option<ControlStamp>,
    session_id: String,
    cwd: String,
    agent_id: Option<String>,
    stop_hook_active: bool,
    tasks: RegistryObservation<BackgroundTaskObservation>,
    wakes: RegistryObservation<ScheduledWakeObservation>,
}

pub struct ClaudeHooks {
    queue: Arc<Mutex<Queue>>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    settings: String,
    binding: InputBinding,
    directory: PathBuf,
    target: DispatchTarget,
    source_prefix: String,
}

impl ClaudeHooks {
    pub fn start(binding: InputBinding, target: &DispatchTarget, inbox: &Path) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/hook", listener.local_addr()?);
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let mut token = String::with_capacity(64);
        for byte in random {
            let _ = write!(token, "{byte:02x}");
        }
        let authorization = format!("Bearer {token}");
        let hook = serde_json::json!([{"hooks":[{
            "type":"http", "url":url, "timeout":3,
            "headers":{"Authorization":authorization}
        }]}]);
        let settings = serde_json::json!({"hooks":{
            "UserPromptSubmit":hook, "Stop":hook
        }})
        .to_string();
        let queue = Arc::new(Mutex::new(Queue::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let directory = std::fs::canonicalize(&binding.location.directory)?;
        let source_prefix = format!(
            "claude-hook:{}",
            inbox
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::other("invalid hook inbox"))?
        );
        let observed = Arc::clone(&queue);
        let stopped = Arc::clone(&shutdown);
        let thread = std::thread::Builder::new()
            .name("manager-claude-hooks".into())
            .spawn(move || serve(&listener, &authorization, &observed, &stopped))?;
        Ok(Self {
            queue,
            shutdown,
            thread: Some(thread),
            settings,
            binding,
            directory,
            target: target.clone(),
            source_prefix,
        })
    }

    pub fn settings(&self) -> &str {
        &self.settings
    }

    #[cfg(test)]
    pub fn test_payloads(&self) -> Result<Vec<HookPayload>, &'static str> {
        self.queue
            .lock()
            .map(|q| q.pending.iter().map(|p| p.payload.clone()).collect())
            .map_err(|_| "hook test queue poisoned")
    }

    /// Called only after Submitting is persisted, under the input and Manager
    /// locks, immediately before the real writer. A captured old/unarmed callback
    /// can never acquire a later generation by waiting in the queue.
    pub fn arm(&self, stamp: &ControlStamp) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.control = Some(stamp.clone());
        }
    }

    pub fn revoke(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.control = None;
        }
    }

    pub fn error(&self) -> Option<String> {
        self.queue.lock().map_or_else(
            |_| Some("Claude hook observer poisoned".into()),
            |q| q.fault.map(str::to_owned),
        )
    }

    /// Read the last Stop snapshot; never a live inventory or a permit.
    /// Matching identity and HTTP token cannot authenticate native origin
    /// against another process running as the same OS user.
    pub fn activity_stop(
        &self,
        current: Option<&ControlStamp>,
        direct_child_alive: bool,
        binding_verified: bool,
    ) -> ActivityStopView {
        let mut view = ActivityStopView {
            manager_id: self.target.manager_id.clone(),
            run: self.target.run.clone(),
            native_session_id: self.binding.session.native_session_id.clone(),
            direct_child_alive,
            callback_sequence: None,
            callback_control: None,
            attribution: StopAttribution::NoCallback,
            background_tasks: RegistryObservation::NotReported,
            scheduled_wakes: RegistryObservation::NotReported,
            stop_hook_active: None,
            observer_error: None,
            all_activity: AllActivityState::Unverified,
        };
        let Ok(queue) = self.queue.lock() else {
            view.observer_error = Some("Claude hook observer poisoned".into());
            return view;
        };
        view.observer_error = queue.fault.map(str::to_owned);
        let stop = queue.last_stop.clone();
        drop(queue);
        let Some(stop) = stop else {
            return view;
        };
        view.callback_sequence = Some(stop.sequence);
        view.callback_control.clone_from(&stop.control);
        view.attribution = if stop.agent_id.is_some()
            || Some(&stop.session_id) != self.binding.session.native_session_id.as_ref()
            || !Path::new(&stop.cwd).is_absolute()
            || std::fs::canonicalize(&stop.cwd).ok().as_ref() != Some(&self.directory)
        {
            StopAttribution::IdentityMismatch
        } else if stop.control.is_none() {
            StopAttribution::NoSubmissionGeneration
        } else if stop.control.as_ref() != current {
            StopAttribution::ControllerChanged
        } else if !binding_verified || !direct_child_alive {
            StopAttribution::BindingUnavailable
        } else {
            StopAttribution::MatchesLiveBinding
        };
        // A later takeover/exit retains the old snapshot with its stale state.
        if !matches!(
            view.attribution,
            StopAttribution::IdentityMismatch | StopAttribution::NoSubmissionGeneration
        ) {
            view.background_tasks.clone_from(&stop.tasks);
            view.scheduled_wakes.clone_from(&stop.wakes);
            view.stop_hook_active = Some(stop.stop_hook_active);
        }
        view
    }

    /// At most four callbacks per poll, in arrival order. A failed save leaves
    /// the head queued. Repeated collection deduplicates the same durable source.
    /// This does not collect or invalidate the separate original-Run receipts.
    pub fn collect(
        &self,
        store: &FileManagerWorkspaces,
        current: &ControlStamp,
        mut verify_binding: impl FnMut() -> Result<(), DispatchError>,
    ) -> Result<usize, DispatchError> {
        let mut queue = self
            .queue
            .lock()
            .map_err(|_| DispatchError::Blocked("Claude hook observer poisoned"))?;
        if let Some(reason) = queue.fault {
            return Err(DispatchError::Blocked(reason));
        }
        let mut collected = 0;
        while let Some(pending) = queue.pending.front().cloned() {
            verify_binding()?;
            let Some(control) = pending.control.filter(|c| c == current) else {
                queue.fault = Some("Claude hook has no matching live submission generation");
                return Err(DispatchError::Blocked(queue.fault.unwrap_or_default()));
            };
            let payload = pending.payload;
            if payload.agent_id.is_some()
                || Some(&payload.session_id) != self.binding.session.native_session_id.as_ref()
                || !Path::new(&payload.cwd).is_absolute()
                || std::fs::canonicalize(&payload.cwd).ok().as_ref() != Some(&self.directory)
            {
                queue.fault = Some("Claude hook native identity/cwd does not match owned Run");
                return Err(DispatchError::Blocked(queue.fault.unwrap_or_default()));
            }
            let event = match &payload.event {
                HookEvent::UserPromptSubmit { prompt } => ClaudeTurnEvent::PromptSubmitted {
                    control,
                    prompt: prompt.clone(),
                },
                HookEvent::Stop { stop_hook_active } => ClaudeTurnEvent::StopHook {
                    control,
                    stop_hook_active: *stop_hook_active,
                },
            };
            let mut saved = store.locked(&self.target.manager_id)?;
            let run = saved
                .snapshot()
                .ledger()
                .runs()
                .get(&self.target.run.run_id)
                .ok_or(DispatchError::Blocked("Claude hook Run missing"))?;
            if run.location != self.binding.location || run.session != self.binding.session {
                return Err(DispatchError::Blocked(
                    "Claude hook original binding changed",
                ));
            }
            let change = Change::ObserveClaudeTurn {
                run: self.target.run.clone(),
                event,
            };
            let source = EventId(format!("{}:{}", self.source_prefix, pending.sequence));
            let rationale = serde_json::to_string(&payload)
                .map_err(io::Error::other)
                .map_err(DispatchError::Encoding)?;
            if let Some(old) = saved
                .snapshot()
                .ledger()
                .history()
                .iter()
                .find(|d| d.source_event == source)
            {
                if old.rationale != rationale
                    || old.changes.as_slice() != std::slice::from_ref(&change)
                {
                    return Err(DispatchError::Blocked("committed Claude hook changed"));
                }
            } else {
                let request = DecisionRequest {
                    operation_id: OperationId(source.0.clone()),
                    source_event: source,
                    expected_revision: saved.snapshot().ledger().revision(),
                    rationale,
                    changes: vec![change],
                };
                // Original-Run observations survive current project unlink/revision.
                saved.transact(saved.snapshot().revision(), request)?;
                collected += 1;
            }
            queue.pending.pop_front();
        }
        drop(queue);
        Ok(collected)
    }
}

impl Drop for ClaudeHooks {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(listener: &TcpListener, authorization: &str, queue: &Mutex<Queue>, shutdown: &AtomicBool) {
    while !shutdown.load(Ordering::Acquire) {
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(_) => {
                fault(queue, "Claude hook listener failed");
                return;
            }
        };
        let control = match queue.lock() {
            Ok(state) => state.control.clone(),
            Err(_) => return,
        };
        let received = read_request::<HookPayload>(&mut stream, authorization, shutdown);
        let accepted = match received {
            Ok(Some(payload)) => match queue.lock() {
                Ok(mut state) if state.pending.len() < MAX_PENDING && state.fault.is_none() => {
                    state.sequence += 1;
                    let sequence = state.sequence;
                    if let HookEvent::Stop { stop_hook_active } = &payload.event {
                        state.last_stop = Some(CapturedStop {
                            sequence,
                            control: control.clone(),
                            session_id: payload.session_id.clone(),
                            cwd: payload.cwd.clone(),
                            agent_id: payload.agent_id.clone(),
                            stop_hook_active: *stop_hook_active,
                            tasks: payload.activity.tasks(),
                            wakes: payload.activity.wakes(),
                        });
                    }
                    state.pending.push_back(PendingHook {
                        sequence,
                        control,
                        payload,
                    });
                    true
                }
                Ok(mut state) => {
                    state.fault = Some("Claude hook queue lost observations");
                    false
                }
                Err(_) => false,
            },
            Ok(None) => false,
            Err(_) => {
                fault(queue, "Claude hook request was incomplete or invalid");
                false
            }
        };
        // These responses carry NO decision fields. HTTP hooks can fail open
        // in Claude; this observer is never a tool-execution policy barrier.
        let status = if accepted {
            "200 OK"
        } else {
            "400 Bad Request"
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        let _ = stream.write_all(response.as_bytes());
    }
}

fn fault(queue: &Mutex<Queue>, reason: &'static str) {
    if let Ok(mut queue) = queue.lock() {
        queue.fault = Some(reason);
    }
}

/// Small, intentionally restricted HTTP/1.1 endpoint: exact path/auth, bounded
/// headers/body, one Content-Length, no transfer encoding, no browser Origin,
/// no keepalive, no outbound access and an absolute per-connection deadline.
pub fn read_request<T: serde::de::DeserializeOwned>(
    stream: &mut TcpStream,
    authorization: &str,
    shutdown: &AtomicBool,
) -> io::Result<Option<T>> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() == HEADER_LIMIT {
            return Err(io::Error::other("hook headers too large"));
        }
        let mut byte = [0];
        read_exact_until(stream, &mut byte, deadline, shutdown)?;
        header.push(byte[0]);
    }
    let header = std::str::from_utf8(&header).map_err(io::Error::other)?;
    let mut lines = header.split("\r\n");
    if lines.next() != Some("POST /hook HTTP/1.1") {
        return Ok(None);
    }
    let mut length = None;
    let mut authorized = false;
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| io::Error::other("invalid header"))?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                if length.is_some() {
                    return Err(io::Error::other("duplicate content length"));
                }
                length = Some(value.trim().parse::<usize>().map_err(io::Error::other)?);
            }
            "authorization" => {
                if authorized || value.trim() != authorization {
                    return Ok(None);
                }
                authorized = true;
            }
            "transfer-encoding" | "origin" => return Ok(None),
            _ => {}
        }
    }
    if !authorized {
        return Ok(None);
    }
    let length = length
        .filter(|n| (1..=MAX_RECEIPT_BYTES).contains(n))
        .ok_or_else(|| io::Error::other("hook body missing or oversized"))?;
    let mut bytes = vec![0; length];
    read_exact_until(stream, &mut bytes, deadline, shutdown)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(io::Error::other)
}

fn read_exact_until(
    stream: &mut TcpStream,
    mut bytes: &mut [u8],
    deadline: Instant,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || shutdown.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "hook request deadline",
            ));
        }
        stream.set_read_timeout(Some(remaining.min(Duration::from_millis(100))))?;
        match stream.read(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "partial hook request",
                ));
            }
            Ok(n) => bytes = &mut bytes[n..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
