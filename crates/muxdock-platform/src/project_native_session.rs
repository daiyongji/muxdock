//! Exact provider-native identity allocation without submitting a model prompt.
//!
//! OpenCode creates an empty durable session through an owned, authenticated,
//! loopback-only temporary server. Its ordinary provider configuration and
//! credentials remain inherited. The returned ID is used with `--session` when
//! the runner starts the interactive tool in the same project directory.

use std::{
    collections::HashMap,
    hash::BuildHasher,
    io::{self, Read},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use reqwest::blocking::{Client, Response};
use serde::Deserialize;

pub mod codex;

const RESPONSE_MAX: u64 = 64 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(15);

struct OwnedServer(Child, bool);

impl Drop for OwnedServer {
    fn drop(&mut self) {
        if !self.1 {
            stop_owned_tree(&self.0);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
fn configure_owned(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    for key in crate::host_service::SERVICE_LOCAL_ENV_KEYS {
        command.env_remove(key);
    }
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_owned(command: &mut Command) {
    for key in crate::host_service::SERVICE_LOCAL_ENV_KEYS {
        command.env_remove(key);
    }
    crate::configure_background_command(command);
}

#[cfg(unix)]
fn stop_owned_tree(child: &Child) {
    if let Ok(raw_pid) = i32::try_from(child.id())
        && let Some(pid) = rustix::process::Pid::from_raw(raw_pid)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

#[cfg(windows)]
fn stop_owned_tree(child: &Child) {
    let mut command = Command::new("taskkill");
    command
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::configure_background_command(&mut command);
    let _ = command.status();
}

#[cfg(not(any(unix, windows)))]
fn stop_owned_tree(_child: &Child) {}

#[derive(Deserialize)]
struct OpenCodeSession {
    id: String,
    directory: String,
}

/// Create one empty, persistent OpenCode session and return its exact native ID.
/// The caller must persist this result before launching `opencode --session ID`.
/// A failed HTTP POST has an uncertain result and is never retried here.
///
/// # Errors
/// Returns invalid approved paths, tool launch/readiness failures, HTTP errors,
/// malformed or oversized responses, and a mismatched session directory.
pub fn create_opencode_session<S: BuildHasher>(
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
    let project_text = project_path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "project path must be UTF-8"))?;
    let port = reserve_port()?;
    let password = random_secret()?;
    let mut command = Command::new(program);
    command
        .args([
            "serve",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .current_dir(project_path)
        .envs(environment)
        .env("OPENCODE_SERVER_USERNAME", "opencode")
        .env("OPENCODE_SERVER_PASSWORD", &password)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_owned(&mut command);
    let mut server = OwnedServer(command.spawn()?, false);
    let client = Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(io::Error::other)?;
    let base = format!("http://127.0.0.1:{port}");
    wait_ready(&client, &base, &password, &mut server)?;
    let response = client
        .post(format!("{base}/session"))
        .basic_auth("opencode", Some(&password))
        .query(&[("directory", project_text)])
        .json(&serde_json::json!({"title": "MuxDock session"}))
        .send()
        .map_err(io::Error::other)?;
    let session: OpenCodeSession = bounded_json(response)?;
    if !valid_opencode_id(&session.id)
        || std::fs::canonicalize(&session.directory)? != std::fs::canonicalize(project_path)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OpenCode returned an invalid session identity or another directory",
        ));
    }
    // GET confirms exactly the returned record. Never search by cwd/title/time.
    let response = client
        .get(format!("{base}/session/{}", session.id))
        .basic_auth("opencode", Some(&password))
        .query(&[("directory", project_text)])
        .send()
        .map_err(io::Error::other)?;
    let verified: OpenCodeSession = bounded_json(response)?;
    if verified.id != session.id || verified.directory != session.directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OpenCode identity verification failed",
        ));
    }
    Ok(session.id)
}

fn reserve_port() -> io::Result<u16> {
    // A bind race cannot authenticate: every process gets a fresh capability.
    // Readiness also checks the exact child remains alive before contacting it.
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

fn random_secret() -> io::Result<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes
        .iter()
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 15)]),
            ]
        })
        .collect())
}

fn wait_ready(
    client: &Client,
    base: &str,
    password: &str,
    server: &mut OwnedServer,
) -> io::Result<()> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Some(status) = server.0.try_wait()? {
            server.1 = true;
            return Err(io::Error::other(format!(
                "OpenCode server exited before readiness ({status})"
            )));
        }
        if let Ok(response) = client
            .get(format!("{base}/global/health"))
            .basic_auth("opencode", Some(password))
            .send()
            && response.status().is_success()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "owned OpenCode server readiness timed out",
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn bounded_json<T: serde::de::DeserializeOwned>(response: Response) -> io::Result<T> {
    let response = response.error_for_status().map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    response.take(RESPONSE_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > RESPONSE_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "provider metadata response exceeds bounds",
        ));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

fn valid_opencode_id(value: &str) -> bool {
    value.starts_with("ses_")
        && (5..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::valid_opencode_id;

    #[test]
    fn native_ids_cannot_escape_the_exact_session_api_path() {
        assert!(valid_opencode_id("ses_ec031b969ffelzJkt1S311Mvae"));
        for value in [
            "",
            "ses_",
            "ses_a/../../other",
            "ses_a?directory=other",
            "session-1",
        ] {
            assert!(!valid_opencode_id(value));
        }
    }
}
