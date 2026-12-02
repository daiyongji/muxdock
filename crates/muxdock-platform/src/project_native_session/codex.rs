use super::{OwnedServer, configure_owned};
use std::{
    collections::HashMap,
    hash::BuildHasher,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const RPC_FRAME_MAX: u64 = 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(20);

struct CodexRpc {
    _watchdog: crate::KillGuard,
    _server: OwnedServer,
    input: ChildStdin,
    messages: Receiver<io::Result<serde_json::Value>>,
}

impl CodexRpc {
    fn start<S: BuildHasher>(
        program: &Path,
        project: &Path,
        environment: &HashMap<String, String, S>,
    ) -> io::Result<Self> {
        let mut command = Command::new(program);
        command
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(project)
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_owned(&mut command);
        let mut server = OwnedServer(command.spawn()?, false);
        let input = server
            .0
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing Codex stdin"))?;
        let output = server
            .0
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing Codex stdout"))?;
        let (sender, messages) = mpsc::sync_channel(64);
        thread::spawn(move || {
            let mut reader = BufReader::new(output);
            loop {
                let mut bytes = Vec::new();
                let result = (&mut reader)
                    .take(RPC_FRAME_MAX + 1)
                    .read_until(b'\n', &mut bytes);
                let parsed = match result {
                    Ok(0) => break,
                    Ok(_) if bytes.len() as u64 > RPC_FRAME_MAX => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Codex metadata frame exceeds bounds",
                    )),
                    Ok(_) => serde_json::from_slice(&bytes).map_err(io::Error::other),
                    Err(error) => Err(error),
                };
                let fatal = parsed.is_err();
                if sender.send(parsed).is_err() || fatal {
                    break;
                }
            }
        });
        let watchdog = crate::arm_kill(server.0.id(), Duration::from_secs(60));
        let mut rpc = Self {
            _server: server,
            input,
            messages,
            _watchdog: watchdog,
        };
        rpc.call(
            1,
            "initialize",
            &serde_json::json!({
                "clientInfo": {"name":"muxdock_host", "version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true}
            }),
        )?;
        rpc.write(&serde_json::json!({"method":"initialized"}))?;
        Ok(rpc)
    }

    fn write(&mut self, message: &serde_json::Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(message).map_err(io::Error::other)?;
        if bytes.len() > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Codex metadata request exceeds bounds",
            ));
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes)?;
        self.input.flush()
    }

    fn call(
        &mut self,
        id: u64,
        method: &str,
        params: &serde_json::Value,
    ) -> io::Result<serde_json::Value> {
        self.write(&serde_json::json!({"id":id,"method":method,"params":params}))?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let message = self.messages.recv_timeout(remaining).map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("Codex {method} did not answer; installed CLI may not support required app-server API")))??;
            if message.get("id").and_then(serde_json::Value::as_u64) != Some(id) {
                continue;
            }
            if message.get("error").is_some() {
                return Err(io::Error::other(format!(
                    "Codex rejected {method}; installed CLI/configuration does not support exact native-session preparation"
                )));
            }
            return message.get("result").cloned().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Codex response has no result")
            });
        }
    }
}

/// Create and durably name an empty Codex thread, then verify exact resume in a
/// second owned app-server. No model turn is submitted. Keep `CODEX_HOME`, config,
/// provider credentials and cwd unchanged. Persist the ID before spawning TUI.
///
/// # Errors
/// Returns invalid paths, unsupported CLI/API/configuration, bounded transport
/// errors, or a native identity that cannot be resumed after app-server exit.
pub fn create_codex_session<S: BuildHasher>(
    program: &Path,
    project_path: &Path,
    environment: &HashMap<String, String, S>,
) -> io::Result<String> {
    if !program.is_absolute() || !project_path.is_absolute() || !project_path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "absolute tool and existing project paths required",
        ));
    }
    let project = project_path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "project path must be UTF-8"))?;
    let id = {
        let mut rpc = CodexRpc::start(program, project_path, environment)?;
        let response = rpc.call(
            2,
            "thread/start",
            &serde_json::json!({"cwd":project,"ephemeral":false}),
        )?;
        let id = thread_identity(&response, project_path)?;
        // thread/start alone may remain memory-only until the first model turn.
        // The documented name operation persists an empty thread without a turn.
        rpc.call(
            3,
            "thread/name/set",
            &serde_json::json!({"threadId":id,"name":"MuxDock session"}),
        )?;
        id
    };
    let mut verification = CodexRpc::start(program, project_path, environment)?;
    let response = verification.call(
        2,
        "thread/resume",
        &serde_json::json!({"threadId":id,"cwd":project}),
    )?;
    if thread_identity(&response, project_path)? != id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Codex resumed a different native session",
        ));
    }
    Ok(id)
}

fn thread_identity(response: &serde_json::Value, project: &Path) -> io::Result<String> {
    let thread = response.get("thread").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Codex response has no thread")
    })?;
    let id = thread
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Codex thread has no native ID")
        })?;
    let cwd = thread
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Codex thread has no cwd"))?;
    if !valid_codex_id(id) || std::fs::canonicalize(cwd)? != std::fs::canonicalize(project)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Codex returned another project or invalid native identity",
        ));
    }
    Ok(id.to_owned())
}

fn valid_codex_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// Check the installed CLI's help before adding the new `--no-daemon` flag.
/// Existing versions without that flag must never receive an unsupported option.
///
/// # Errors
/// Returns launch/timeout errors or a failed help invocation.
pub fn supports_codex_no_daemon<S: BuildHasher>(
    program: &Path,
    environment: &HashMap<String, String, S>,
) -> io::Result<bool> {
    let mut command = Command::new(program);
    command.arg("--help").envs(environment);
    for key in crate::host_service::SERVICE_LOCAL_ENV_KEYS {
        command.env_remove(key);
    }
    let output = crate::output_with_deadline(command, Duration::from_secs(5))?;
    if !output.status.success() {
        return Err(io::Error::other(
            "Codex --help failed; cannot verify CLI launch capabilities",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .any(|word| word == "--no-daemon"))
}

#[cfg(test)]
mod tests {
    use super::valid_codex_id;

    #[test]
    fn only_exact_native_uuids_are_accepted() {
        assert!(valid_codex_id("01a13fd2-263e-7b12-b159-4d8280c2f0ca"));
        for invalid in [
            "",
            "latest",
            "../other",
            "01a13fd2_263e-7b12-b159-4d8280c2f0ca",
        ] {
            assert!(!valid_codex_id(invalid));
        }
    }
}
