//! Process-level Agent Bridge checks.
//!
//! These tests exercise the same stdio boundary an MCP host uses.  The
//! Broker is a loopback instance, while Host and Client Executor are real
//! `muxdock` processes with separate runtimes and pipes.

#![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use muxdock_broker::{config::BrokerConfig, server};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const CHILD_TIMEOUT: Duration = Duration::from_secs(15);
const LINE_TIMEOUT: Duration = Duration::from_secs(10);

fn hidden_muxdock_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_muxdock"));
    muxdock_platform::configure_background_command(&mut command);
    command
}

struct Broker {
    url: String,
    task: JoinHandle<io::Result<()>>,
}

impl Broker {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 2;
        let task = tokio::spawn(server::serve(listener, config));
        Self {
            url: format!("ws://{address}/ws"),
            task,
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Lines {
    receiver: Receiver<io::Result<String>>,
}

impl Lines {
    fn spawn<R>(reader: R) -> Self
    where
        R: io::Read + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let done = line.is_err() || sender.send(line).is_err();
                if done {
                    break;
                }
            }
        });
        Self { receiver }
    }

    fn next(&self, timeout: Duration) -> Result<String, String> {
        self.receiver
            .recv_timeout(timeout)
            .map_err(|error| format!("child output did not arrive before timeout: {error}"))?
            .map_err(|error| format!("child output read failed: {error}"))
    }
}

struct OwnedChild(Option<Child>);

impl OwnedChild {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> Result<&mut Child, String> {
        self.0
            .as_mut()
            .ok_or_else(|| "child already consumed".to_owned())
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for_exit(child: &mut OwnedChild, deadline: Duration) -> Result<ExitStatus, String> {
    let started = Instant::now();
    loop {
        if let Some(status) = child
            .child_mut()?
            .try_wait()
            .map_err(|error| error.to_string())?
        {
            return Ok(status);
        }
        if started.elapsed() >= deadline {
            return Err("child did not exit before watchdog deadline".to_owned());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn send_json(writer: &mut impl Write, value: &Value) -> Result<(), String> {
    serde_json::to_writer(&mut *writer, value).map_err(|error| error.to_string())?;
    writer.write_all(b"\n").map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())
}

fn next_json(lines: &Lines, id: u64) -> Result<Value, String> {
    let started = Instant::now();
    loop {
        let remaining = LINE_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(format!("JSON-RPC response id {id} did not arrive"));
        }
        let line = lines.next(remaining)?;
        let value: Value = serde_json::from_str(&line)
            .map_err(|error| format!("invalid JSON-RPC line from Host: {error}"))?;
        if value.get("id") == Some(&json!(id)) {
            return Ok(value);
        }
        // Capability updates are notifications. They are intentionally
        // ignored while waiting for the response to the caller's request.
        if value.get("id").is_none() {
            continue;
        }
        return Err(format!(
            "unexpected JSON-RPC response while waiting for id {id}"
        ));
    }
}

fn wait_for_tools_changed(lines: &Lines) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let remaining = LINE_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("Host did not report Client capability readiness".to_owned());
        }
        let line = lines.next(remaining)?;
        let value: Value = serde_json::from_str(&line)
            .map_err(|error| format!("invalid JSON-RPC notification from Host: {error}"))?;
        if value["method"] == "notifications/tools/list_changed" {
            return Ok(());
        }
    }
}

fn invite_from_stderr(lines: &Lines) -> Result<String, String> {
    let started = Instant::now();
    loop {
        let remaining = LINE_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("Host did not print an Agent Bridge invite".to_owned());
        }
        let line = lines.next(remaining)?;
        if let Some((_, invite)) = line.split_once("bearer; keep private): ") {
            if invite.trim().is_empty() || invite.contains('\n') {
                return Err("Host printed an empty Agent Bridge invite".to_owned());
            }
            return Ok(invite.trim().to_owned());
        }
    }
}

fn command_argv(marker: &Path) -> (Vec<String>, Vec<String>) {
    if std::env::consts::OS == "windows" {
        let valid = vec![
            "cmd.exe".into(),
            "/C".into(),
            "echo".into(),
            "bridge".into(),
        ];
        let invalid = vec![
            "cmd.exe".into(),
            "/C".into(),
            format!("echo forbidden>{}", marker.display()),
        ];
        (valid, invalid)
    } else {
        let valid = vec!["sh".into(), "-c".into(), "printf bridge".into()];
        let invalid = vec![
            "sh".into(),
            "-c".into(),
            format!("printf forbidden > '{}'", marker.display()),
        ];
        (valid, invalid)
    }
}

fn write_policy(path: &Path, valid: &[String]) -> io::Result<()> {
    write_policy_rules(
        path,
        &[json!({
            "capability_id": "workspace",
            "argv": valid,
            "cwd_relative": "",
            "max_timeout_ms": 5000
        })],
    )
}

fn write_policy_rules(path: &Path, commands: &[Value]) -> io::Result<()> {
    let policy = json!({
        "version": 1,
        "commands": commands,
    });
    fs::write(path, serde_json::to_vec(&policy).unwrap())
}

fn spawn_host(
    broker_url: &str,
) -> io::Result<(OwnedChild, Lines, Lines, std::process::ChildStdin)> {
    let mut child = hidden_muxdock_command()
        .args([
            "--agent-bridge-mcp",
            "--broker-url",
            broker_url,
            "--agent-bridge-loopback",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().unwrap();
    let stdout = Lines::spawn(child.stdout.take().unwrap());
    let stderr = Lines::spawn(child.stderr.take().unwrap());
    Ok((OwnedChild::new(child), stdout, stderr, stdin))
}

fn initialize_mcp(writer: &mut impl Write, lines: &Lines) -> Result<(), String> {
    send_json(
        writer,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    )?;
    let initialize = next_json(lines, 1)?;
    assert_eq!(
        initialize["result"]["capabilities"]["tools"],
        json!({"listChanged": true})
    );
    send_json(
        writer,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
}

fn spawn_executor(
    workspace: &Path,
    policy: &Path,
    ssh_policy: Option<&Path>,
    invite: &str,
) -> Result<(OwnedChild, Lines, std::process::ChildStdin), Box<dyn std::error::Error>> {
    let mut args = vec![
        OsString::from("--agent-bridge-executor"),
        OsString::from("-"),
        OsString::from("--agent-bridge-workspace"),
        workspace.as_os_str().to_owned(),
        OsString::from("--agent-bridge-command-policy"),
        policy.as_os_str().to_owned(),
        OsString::from("--agent-bridge-loopback"),
    ];
    if let Some(path) = ssh_policy {
        args.push("--agent-bridge-ssh-policy".into());
        args.push(path.as_os_str().to_owned());
    }
    let child = hidden_muxdock_command()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut child = OwnedChild::new(child);
    let stderr = Lines::spawn(child.child_mut()?.stderr.take().unwrap());
    let mut stdin = child.child_mut()?.stdin.take().unwrap();
    stdin.write_all(invite.as_bytes())?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    Ok((child, stderr, stdin))
}

fn invoke(
    writer: &mut impl Write,
    id: u64,
    capability_id: &str,
    argv: &[String],
) -> Result<(), String> {
    send_json(
        writer,
        &json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":"agent_bridge_execute","arguments":{
                "capability_id":capability_id, "cwd_relative":"", "argv":argv,
                "timeout_ms":5000
            }}
        }),
    )
}

fn safe_diagnostics(lines: &Lines) -> Vec<String> {
    lines
        .receiver
        .try_iter()
        .map(|line| match line {
            Ok(line) if !line.contains("muxdock://") => line,
            Ok(_) => "<redacted Agent Bridge invite>".to_owned(),
            Err(_) => "<diagnostic read failed>".to_owned(),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_bridge_stdio_pairs_real_host_and_executor() -> Result<(), Box<dyn std::error::Error>>
{
    let broker = Broker::start().await;
    let temporary = tempfile::tempdir()?;
    let workspace = temporary.path().join("workspace");
    fs::create_dir(&workspace)?;
    let marker = workspace.join("must-not-exist.txt");
    let policy_path = temporary.path().join("command-policy.json");
    let (valid, invalid) = command_argv(&marker);
    write_policy(&policy_path, &valid)?;

    let (mut host, host_out, host_err, mut host_stdin) = spawn_host(&broker.url)?;
    let invite = invite_from_stderr(&host_err)?;

    // MCP lifecycle is available while the room is waiting for its Executor.
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    )?;
    let initialize = next_json(&host_out, 1)?;
    assert_eq!(
        initialize["result"]["capabilities"]["tools"],
        json!({"listChanged": true})
    );
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )?;
    let before_executor = next_json(&host_out, 2)?;
    assert_eq!(before_executor["result"]["tools"], json!([]));

    let mut client = hidden_muxdock_command()
        .args([
            "--agent-bridge-executor",
            "-",
            "--agent-bridge-workspace",
            workspace.to_str().unwrap(),
            "--agent-bridge-command-policy",
            policy_path.to_str().unwrap(),
            "--agent-bridge-loopback",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let client_err = Lines::spawn(client.stderr.take().unwrap());
    let mut client_stdin = client.stdin.take().unwrap();
    client_stdin.write_all(invite.as_bytes())?;
    client_stdin.write_all(b"\n")?;
    client_stdin.flush()?;
    let mut client_guard = OwnedChild::new(client);

    if let Err(error) = wait_for_tools_changed(&host_out) {
        let diagnostics = safe_diagnostics(&client_err);
        let host_diagnostics = safe_diagnostics(&host_err);
        return Err(format!(
            "{error}; client stderr: {diagnostics:?}; host stderr: {host_diagnostics:?}"
        )
        .into());
    }
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
    )?;
    let after_executor = next_json(&host_out, 3)?;
    let tools = after_executor["result"]["tools"]
        .as_array()
        .ok_or("tools missing")?;
    assert_eq!(tools.len(), 1);
    assert!(
        tools[0]["inputSchema"]["properties"]["capability_id"]["enum"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
    );

    let call = |id: u64, argv: &[String], writer: &mut std::process::ChildStdin| {
        send_json(
            writer,
            &json!({
                "jsonrpc":"2.0", "id": id, "method":"tools/call",
                "params":{"name":"agent_bridge_execute","arguments":{
                    "capability_id":"workspace", "cwd_relative":"", "argv":argv,
                    "timeout_ms":5000
                }}
            }),
        )
    };
    let success = command_argv(&marker).0;
    call(4, &success, &mut host_stdin)?;
    let first = next_json(&host_out, 4)?;
    assert_eq!(first["result"]["isError"], false);
    assert!(
        first["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("bridge"))
    );

    // JSON-RPC identity is a session-level replay fence. Reusing an ID after
    // the first call must not execute the approved command a second time.
    call(4, &success, &mut host_stdin)?;
    let duplicate = next_json(&host_out, 4)?;
    assert_eq!(duplicate["error"]["code"], -32600);

    call(5, &invalid, &mut host_stdin)?;
    let rejected = next_json(&host_out, 5)?;
    assert_eq!(rejected["result"]["isError"], true);
    assert!(!marker.exists(), "rejected command created its marker");

    call(6, &success, &mut host_stdin)?;
    let second = next_json(&host_out, 6)?;
    assert_eq!(second["result"]["isError"], false);

    // Closing MCP stdin is a clean lifecycle boundary. Keep the invite pipe
    // open until the Executor has joined, then clean up both children.
    drop(host_stdin);
    let host_status = wait_for_exit(&mut host, CHILD_TIMEOUT)?;
    assert!(host_status.code().is_some());
    drop(client_stdin);
    let _ = wait_for_exit(&mut client_guard, CHILD_TIMEOUT);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_bridge_ssh_advertisement_keeps_target_details_client_only()
-> Result<(), Box<dyn std::error::Error>> {
    let broker = Broker::start().await;
    let temporary = tempfile::tempdir()?;
    let workspace = temporary.path().join("workspace");
    fs::create_dir(&workspace)?;
    let marker = workspace.join("ssh-must-not-run.txt");
    let (valid, _) = command_argv(&marker);
    let command_policy = temporary.path().join("command-policy.json");
    write_policy(&command_policy, &valid)?;
    let ssh_policy = temporary.path().join("ssh-policy.json");
    fs::write(
        &ssh_policy,
        serde_json::to_vec(&json!({
            "version": 1,
            "targets": [
                {
                    "capability_id": "ssh-lan",
                    "label": "LAN application",
                    "host": "lan-alias",
                    "user": "private-user",
                    "cwd": "/srv/private-app",
                    "port": 2222
                },
                {
                    "capability_id": "ssh-default-user",
                    "label": "LAN alias default user",
                    "host": "lan-default-alias",
                    "cwd": "/srv/default-app",
                    "port": null
                }
            ]
        }))?,
    )?;

    let (mut host, host_out, host_err, mut host_stdin) = spawn_host(&broker.url)?;
    let invite = invite_from_stderr(&host_err)?;
    initialize_mcp(&mut host_stdin, &host_out)?;
    let (mut client_guard, client_err, client_stdin) =
        spawn_executor(&workspace, &command_policy, Some(&ssh_policy), &invite)?;
    if let Err(error) = wait_for_tools_changed(&host_out) {
        return Err(format!(
            "{error}; client stderr: {:?}; host stderr: {:?}",
            safe_diagnostics(&client_err),
            safe_diagnostics(&host_err)
        )
        .into());
    }

    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":10,"method":"tools/list"}),
    )?;
    let listed = next_json(&host_out, 10)?;
    let tool = listed["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.first())
        .ok_or("Agent Bridge tool missing")?;
    let tool_text = serde_json::to_string(tool)?;
    assert!(tool_text.contains("ssh-lan"));
    assert!(tool_text.contains("ssh-default-user"));
    assert!(tool_text.contains("LAN application"));
    assert!(!tool_text.contains("lan-alias"));
    assert!(!tool_text.contains("private-user"));
    assert!(!tool_text.contains("/srv/private-app"));
    assert!(!tool_text.contains("lan-default-alias"));
    assert!(!tool_text.contains("/srv/default-app"));

    // The command policy is explicitly scoped to the local workspace. A
    // request naming the advertised SSH capability is denied before any SSH
    // process is created, while the same approved command remains local-only.
    invoke(&mut host_stdin, 11, "ssh-lan", &valid)?;
    let ssh_result = next_json(&host_out, 11)?;
    assert_eq!(ssh_result["result"]["isError"], true);
    assert!(!marker.exists());
    invoke(&mut host_stdin, 12, "workspace", &valid)?;
    let local_result = next_json(&host_out, 12)?;
    assert_eq!(local_result["result"]["isError"], false);

    drop(client_stdin);
    let _ = client_guard.child_mut()?.kill();
    let _ = wait_for_exit(&mut client_guard, CHILD_TIMEOUT);
    // A disconnected Executor revokes its capabilities without tearing down
    // the MCP control session: the Host can still answer health and listing
    // requests, but must expose no stale SSH or workspace target.
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":13,"method":"tools/list"}),
    )?;
    let after_disconnect = next_json(&host_out, 13)?;
    assert_eq!(after_disconnect["result"]["tools"], json!([]));
    send_json(
        &mut host_stdin,
        &json!({"jsonrpc":"2.0","id":14,"method":"ping"}),
    )?;
    let ping = next_json(&host_out, 14)?;
    assert_eq!(ping["result"], json!({}));
    drop(host_stdin);
    let _ = wait_for_exit(&mut host, CHILD_TIMEOUT);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_bridge_mcp_eof_before_executor_is_a_clean_exit()
-> Result<(), Box<dyn std::error::Error>> {
    let broker = Broker::start().await;
    let (mut host, host_out, host_err, host_stdin) = spawn_host(&broker.url)?;
    let invite = invite_from_stderr(&host_err)?;
    assert!(invite.starts_with("muxdock://join?"));
    drop(host_stdin);
    let status = wait_for_exit(&mut host, CHILD_TIMEOUT)?;
    assert!(status.code().is_some());
    // The process must have no MCP stdout protocol frames after EOF.
    assert!(host_out.receiver.try_recv().is_err());
    Ok(())
}

#[test]
fn agent_bridge_cli_rejects_mixed_headless_modes_before_network()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = hidden_muxdock_command()
        .args([
            "--agent-bridge-mcp",
            "--broker-url",
            "ws://127.0.0.1:1/ws",
            "--agent-bridge-loopback",
            "--computer-use-mcp",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let started = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        assert!(
            started.elapsed() < CHILD_TIMEOUT,
            "mixed mode did not fail promptly"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[agent-bridge-mcp]"));
    assert!(!stderr.contains("opening Broker room"));
    Ok(())
}
