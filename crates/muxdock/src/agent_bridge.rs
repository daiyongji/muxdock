//! Broker transport for the Agent Bridge Host/Client Executor pair.
//!
//! This module deliberately owns transport only. Host Agent adapters and the
//! Client process policy consume the typed requests/events here; terminal
//! sharing remains in [`crate::live_share`].

#![allow(dead_code)]

use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fs,
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use muxdock_core::agent_bridge::{ToolCall, ToolResult};
use muxdock_core::agent_bridge_mcp;
use muxdock_core::agent_bridge_mcp::{McpAction, McpHostSession};
use muxdock_core::profile::SshTarget;
use muxdock_platform::client_executor::{ClientExecutorCapability, ClientExecutorPlanner};
use muxdock_share_proto::{
    SHARE_PROTOCOL_VERSION,
    control::{self, ControlFrameV1, JoinerPhase},
    execution::{
        CapabilityAdvertisementV1, CapabilityCallV1, CapabilityEventV1, ExecuteRequestV1,
        ExecutionEventV1,
    },
    execution_state::{HostSession, ToolReply},
    ids::{ClientId, RoomKey, SessionId},
    invite::{BrokerUrlPolicy, Invite, parse_broker_url},
    payload::{RouteMetadataV1, SealedPayloadV1, SealedRoute, SenderId},
    sealed::{self, Recipient, SequenceTracker},
};
use serde_json::Value;
use tokio::{net::TcpStream, time};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use url::Url;

const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Keep the Broker room's activity timestamp fresh while a command or pairing
/// step is otherwise waiting for incoming data. Broker configurations permit
/// a one-second room idle timeout, so use a shorter interval rather than
/// relying on the production default.
const BRIDGE_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);
const MCP_INPUT_MAX_BYTES: usize = 64 * 1024;
const MCP_OUTPUT_MAX_BYTES: usize = 2 * 1024 * 1024;
type BridgeSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// CLI flag selecting the Host-side Agent Bridge MCP stdio service.
pub const MCP_ARG: &str = "--agent-bridge-mcp";
const BROKER_ARG: &str = "--broker-url";
const LOOPBACK_ARG: &str = "--agent-bridge-loopback";
const MCP_USAGE: &str = "expected --agent-bridge-mcp <broker-url> or --agent-bridge-mcp --broker-url <broker-url> (use --agent-bridge-loopback only for a loopback ws:// Broker)";

/// Parsed, explicit scope for the headless Host-side MCP service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCliConfig {
    broker: Url,
    policy: BrokerUrlPolicy,
}

/// Parse the Agent Bridge MCP launcher arguments.
///
/// The broker URL is configuration, not a bearer invite, so it may be passed
/// in argv either positionally after the mode flag or through `--broker-url`.
/// The invite itself is created at runtime and printed only to stderr for the
/// Client Executor pairing step.
///
/// # Errors
/// Returns a bounded usage or broker-policy error. No network or filesystem
/// access occurs here.
pub fn parse_mcp_cli(args: &[OsString]) -> Result<Option<McpCliConfig>, String> {
    let has_mcp_mode = args.iter().any(|arg| {
        let encoded = arg.as_encoded_bytes();
        encoded == MCP_ARG.as_bytes() || encoded.starts_with(b"--agent-bridge-mcp=")
    });
    if !has_mcp_mode {
        let has_executor_mode = args.iter().any(|arg| {
            let encoded = arg.as_encoded_bytes();
            encoded == EXECUTOR_ARG.as_bytes() || encoded.starts_with(b"--agent-bridge-executor=")
        });
        let has_bridge_flags = args.iter().any(|arg| {
            let encoded = arg.as_encoded_bytes();
            encoded.starts_with(b"--agent-bridge-")
                || encoded == BROKER_ARG.as_bytes()
                || encoded.starts_with(b"--broker-url=")
        });
        if has_bridge_flags && !has_executor_mode {
            return Err(MCP_USAGE.to_owned());
        }
        return Ok(None);
    }
    let mut selected = false;
    let mut broker = None;
    let mut loopback = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == MCP_ARG {
            if selected {
                return Err(MCP_USAGE.to_owned());
            }
            selected = true;
        } else if arg == BROKER_ARG {
            if broker.is_some() {
                return Err(MCP_USAGE.to_owned());
            }
            let value = args.next().ok_or_else(|| MCP_USAGE.to_owned())?;
            let value = value.to_str().ok_or_else(|| MCP_USAGE.to_owned())?;
            broker = Some(value.trim().to_owned());
        } else if arg == LOOPBACK_ARG {
            if loopback {
                return Err(MCP_USAGE.to_owned());
            }
            loopback = true;
        } else if selected && broker.is_none() {
            let value = arg.to_str().ok_or_else(|| MCP_USAGE.to_owned())?;
            broker = Some(value.trim().to_owned());
        } else {
            return Err(MCP_USAGE.to_owned());
        }
    }
    if !selected {
        return Err(MCP_USAGE.to_owned());
    }
    let policy = if loopback {
        BrokerUrlPolicy::LoopbackDevelopment
    } else {
        BrokerUrlPolicy::Production
    };
    let encoded = broker.ok_or_else(|| MCP_USAGE.to_owned())?;
    let broker = parse_broker_url(&encoded, policy)
        .map_err(|error| format!("invalid Agent Bridge broker URL: {error}"))?;
    Ok(Some(McpCliConfig { broker, policy }))
}

/// Run the Host-side Agent Bridge MCP service without opening a GUI.
///
/// The process creates a fresh Broker room, writes the bearer invite to
/// stderr, waits for exactly one Client Executor, then serves newline-delimited
/// MCP JSON-RPC on stdin/stdout.
#[must_use]
pub fn run_mcp_cli(config: McpCliConfig) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("[agent-bridge-mcp] runtime initialization failed: {error}");
            return 2;
        }
    };
    match runtime.block_on(run_mcp_cli_async(config)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[agent-bridge-mcp] {error}");
            2
        }
    }
}

async fn run_mcp_cli_async(config: McpCliConfig) -> Result<(), String> {
    eprintln!("[agent-bridge-mcp] opening Broker room");
    let (host, invite) = HostTransport::open(config.broker, config.policy).await?;
    let invite_text = invite.to_invite_string();
    eprintln!(
        "[agent-bridge-mcp] Client Executor invite (bearer; keep private): {}",
        invite_text.expose_secret()
    );
    eprintln!("[agent-bridge-mcp] waiting for Client Executor while serving MCP stdio");
    let reader = io::BufReader::new(io::stdin());
    let writer = io::stdout();
    serve_mcp_stdio(
        host,
        None,
        format!("agent-bridge-mcp-{}", std::process::id()),
        reader,
        writer,
    )
    .await
}

/// CLI flag selecting the headless Client-side Agent Bridge Executor.
pub const EXECUTOR_ARG: &str = "--agent-bridge-executor";
const EXECUTOR_WORKSPACE_ARG: &str = "--agent-bridge-workspace";
const EXECUTOR_POLICY_ARG: &str = "--agent-bridge-command-policy";
const EXECUTOR_FILE_POLICY_ARG: &str = "--agent-bridge-file-policy";
const EXECUTOR_SSH_POLICY_ARG: &str = "--agent-bridge-ssh-policy";
const EXECUTOR_LOOPBACK_ARG: &str = "--agent-bridge-loopback";
const EXECUTOR_INVITE_STDIN: &str = "-";
const EXECUTOR_USAGE: &str = "expected --agent-bridge-executor <invite|-> [--agent-bridge-workspace <absolute directory> | --agent-bridge-ssh-policy <absolute JSON file>] --agent-bridge-command-policy <absolute JSON file> (use --agent-bridge-loopback only for a loopback ws:// Broker)";
const EXECUTOR_MAX_TIMEOUT_MS: u64 = 5 * 60 * 1_000;
const EXECUTOR_TIMEOUT: Duration = Duration::from_mins(5);

#[derive(Clone, PartialEq, Eq)]
enum ExecutorInviteSource {
    Argument(String),
    Stdin,
}

/// Parsed, explicit scope for the headless Client-side Executor.
///
/// The invite is retained only long enough to establish the encrypted Broker
/// transport. It is never logged or included in diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct ExecutorCliConfig {
    invite: ExecutorInviteSource,
    workspace: Option<PathBuf>,
    command_policy: PathBuf,
    file_policy: Option<PathBuf>,
    ssh_policy: Option<PathBuf>,
    policy: BrokerUrlPolicy,
}

/// Return whether argv contains a flag reserved for the Executor mode.
///
/// The loopback flag is shared with the Host MCP mode, so it is intentionally
/// omitted here; an explicit Executor/workspace flag selects this mode before
/// the Host parser runs.
#[must_use]
pub fn has_executor_cli_args(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        let encoded = arg.as_encoded_bytes();
        encoded == EXECUTOR_ARG.as_bytes()
            || encoded.starts_with(b"--agent-bridge-executor=")
            || encoded.starts_with(b"--agent-bridge-executor-")
            || encoded == EXECUTOR_WORKSPACE_ARG.as_bytes()
            || encoded.starts_with(b"--agent-bridge-workspace=")
            || encoded.starts_with(b"--agent-bridge-workspace-")
            || encoded == EXECUTOR_POLICY_ARG.as_bytes()
            || encoded.starts_with(b"--agent-bridge-command-policy=")
            || encoded.starts_with(b"--agent-bridge-command-policy-")
            || encoded == EXECUTOR_FILE_POLICY_ARG.as_bytes()
            || encoded.starts_with(b"--agent-bridge-file-policy=")
            || encoded.starts_with(b"--agent-bridge-file-policy-")
            || encoded == EXECUTOR_SSH_POLICY_ARG.as_bytes()
            || encoded.starts_with(b"--agent-bridge-ssh-policy=")
            || encoded.starts_with(b"--agent-bridge-ssh-policy-")
    })
}

/// Parse the Agent Bridge Client Executor launcher arguments.
///
/// The workspace is an explicit Client-owned capability. Its absolute path is
/// accepted here without touching the filesystem; canonicalization happens
/// while constructing the planner, immediately before joining the room. Use
/// `-` as the invite argument to keep bearer material out of process listings
/// and read it from stdin instead.
///
/// # Errors
/// Returns a bounded usage error. No network or filesystem access occurs here.
pub fn parse_executor_cli(args: &[OsString]) -> Result<Option<ExecutorCliConfig>, String> {
    if !args.iter().any(is_executor_reserved) {
        return Ok(None);
    }
    let mut selected = false;
    let mut invite = None;
    let mut workspace = None;
    let mut command_policy = None;
    let mut file_policy = None;
    let mut ssh_policy = None;
    let mut loopback = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == EXECUTOR_ARG {
            if selected || invite.is_some() {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            selected = true;
            let value = args.next().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
            if value == EXECUTOR_INVITE_STDIN {
                invite = Some(ExecutorInviteSource::Stdin);
            } else {
                let value = value.to_str().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
                if value.trim().is_empty() || value.len() > muxdock_share_proto::INVITE_MAX_BYTES {
                    return Err("Agent Bridge invite is empty or too long".to_owned());
                }
                invite = Some(ExecutorInviteSource::Argument(value.to_owned()));
            }
        } else if arg == EXECUTOR_WORKSPACE_ARG {
            if workspace.is_some() {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            let value = args.next().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err("Agent Bridge workspace must be an absolute directory".to_owned());
            }
            workspace = Some(path);
        } else if arg == EXECUTOR_POLICY_ARG {
            if command_policy.is_some() {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            let value = args.next().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err("Agent Bridge command policy must be an absolute JSON file".to_owned());
            }
            command_policy = Some(path);
        } else if arg == EXECUTOR_FILE_POLICY_ARG {
            if file_policy.is_some() {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            let value = args.next().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err("Agent Bridge file policy must be an absolute JSON file".to_owned());
            }
            file_policy = Some(path);
        } else if arg == EXECUTOR_SSH_POLICY_ARG {
            if ssh_policy.is_some() {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            let value = args.next().ok_or_else(|| EXECUTOR_USAGE.to_owned())?;
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err("Agent Bridge SSH policy must be an absolute JSON file".to_owned());
            }
            ssh_policy = Some(path);
        } else if arg == EXECUTOR_LOOPBACK_ARG {
            if loopback {
                return Err(EXECUTOR_USAGE.to_owned());
            }
            loopback = true;
        } else {
            return Err(EXECUTOR_USAGE.to_owned());
        }
    }
    if !selected {
        return Err(EXECUTOR_USAGE.to_owned());
    }
    if workspace.is_none() && ssh_policy.is_none() {
        return Err(EXECUTOR_USAGE.to_owned());
    }
    Ok(Some(ExecutorCliConfig {
        invite: invite.ok_or_else(|| EXECUTOR_USAGE.to_owned())?,
        workspace,
        command_policy: command_policy.ok_or_else(|| EXECUTOR_USAGE.to_owned())?,
        file_policy,
        ssh_policy,
        policy: if loopback {
            BrokerUrlPolicy::LoopbackDevelopment
        } else {
            BrokerUrlPolicy::Production
        },
    }))
}

fn is_executor_reserved(arg: &OsString) -> bool {
    let encoded = arg.as_encoded_bytes();
    encoded == EXECUTOR_ARG.as_bytes()
        || encoded.starts_with(b"--agent-bridge-executor=")
        || encoded.starts_with(b"--agent-bridge-executor-")
        || encoded == EXECUTOR_WORKSPACE_ARG.as_bytes()
        || encoded.starts_with(b"--agent-bridge-workspace=")
        || encoded.starts_with(b"--agent-bridge-workspace-")
        || encoded == EXECUTOR_POLICY_ARG.as_bytes()
        || encoded.starts_with(b"--agent-bridge-command-policy=")
        || encoded.starts_with(b"--agent-bridge-command-policy-")
        || encoded == EXECUTOR_FILE_POLICY_ARG.as_bytes()
        || encoded.starts_with(b"--agent-bridge-file-policy=")
        || encoded.starts_with(b"--agent-bridge-file-policy-")
        || encoded == EXECUTOR_SSH_POLICY_ARG.as_bytes()
        || encoded.starts_with(b"--agent-bridge-ssh-policy=")
        || encoded.starts_with(b"--agent-bridge-ssh-policy-")
        || encoded == EXECUTOR_LOOPBACK_ARG.as_bytes()
}

/// Run the Client-side Agent Bridge Executor without opening a GUI.
#[must_use]
pub fn run_executor_cli(config: ExecutorCliConfig) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("[agent-bridge-executor] runtime initialization failed: {error}");
            return 2;
        }
    };
    match runtime.block_on(run_executor_cli_async(config)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[agent-bridge-executor] {error}");
            2
        }
    }
}

async fn run_executor_cli_async(config: ExecutorCliConfig) -> Result<(), String> {
    let encoded = match config.invite {
        ExecutorInviteSource::Argument(encoded) => encoded,
        ExecutorInviteSource::Stdin => read_executor_invite_from_stdin()?,
    };
    let invite = Invite::parse_with_policy(encoded.trim(), config.policy)
        .map_err(|error| format!("invalid Agent Bridge invite: {error}"))?;
    let policy_bytes = read_bounded_json_file(&config.command_policy, "command policy")?;
    let command_policy =
        muxdock_platform::client_executor::ClientExecutorPolicy::from_json(&policy_bytes)
            .map_err(|error| format!("invalid Agent Bridge command policy: {error}"))?;
    let file_policy = if let Some(path) = config.file_policy {
        let bytes = read_bounded_json_file(&path, "file policy")?;
        muxdock_platform::client_executor::ClientExecutorFilePolicy::from_json(&bytes)
            .map_err(|error| format!("invalid Agent Bridge file policy: {error}"))?
    } else {
        muxdock_platform::client_executor::ClientExecutorFilePolicy::deny_all()
    };
    let mut capabilities = Vec::new();
    if let Some(workspace) = config.workspace {
        capabilities.push(
            ClientExecutorCapability::local(
                "workspace",
                "local workspace",
                workspace,
                EXECUTOR_MAX_TIMEOUT_MS,
            )
            .map_err(|error| format!("could not configure Agent Bridge workspace: {error}"))?,
        );
    }
    if let Some(path) = config.ssh_policy {
        let bytes = read_bounded_json_file(&path, "SSH policy")?;
        capabilities.extend(parse_ssh_policy(&bytes)?);
    }
    let planner =
        ClientExecutorPlanner::new_with_policies(capabilities, command_policy, file_policy)
            .map_err(|error| format!("could not configure Agent Bridge workspace: {error}"))?;
    let transport = ExecutorTransport::join(invite).await?;
    run_executor_loop(transport, planner, EXECUTOR_TIMEOUT).await
}

const SSH_POLICY_MAX_BYTES: usize = 128 * 1024;
const SSH_POLICY_MAX_TARGETS: usize = 64;

fn read_bounded_json_file(path: &PathBuf, label: &str) -> Result<Vec<u8>, String> {
    let metadata =
        fs::metadata(path).map_err(|_| format!("could not read Agent Bridge {label}"))?;
    if !metadata.is_file() || metadata.len() > SSH_POLICY_MAX_BYTES as u64 {
        return Err(format!("Agent Bridge {label} is invalid or too large"));
    }
    fs::read(path).map_err(|_| format!("could not read Agent Bridge {label}"))
}

fn parse_ssh_policy(bytes: &[u8]) -> Result<Vec<ClientExecutorCapability>, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| "invalid Agent Bridge SSH policy JSON".to_owned())?;
    let root = value
        .as_object()
        .ok_or_else(|| "Agent Bridge SSH policy must be an object".to_owned())?;
    ensure_keys(root, &["version", "targets"])?;
    if root.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("Agent Bridge SSH policy has an unsupported version".to_owned());
    }
    let targets = root
        .get("targets")
        .and_then(Value::as_array)
        .ok_or_else(|| "Agent Bridge SSH policy targets must be an array".to_owned())?;
    if targets.is_empty() || targets.len() > SSH_POLICY_MAX_TARGETS {
        return Err("Agent Bridge SSH policy has an invalid target count".to_owned());
    }
    targets
        .iter()
        .map(parse_ssh_target)
        .collect::<Result<Vec<_>, _>>()
}

fn parse_ssh_target(value: &Value) -> Result<ClientExecutorCapability, String> {
    let target = value
        .as_object()
        .ok_or_else(|| "Agent Bridge SSH policy target must be an object".to_owned())?;
    ensure_keys(
        target,
        &["capability_id", "label", "host", "user", "cwd", "port"],
    )?;
    let capability_id = required_string(target, "capability_id")?;
    let label = required_string(target, "label")?;
    let host = required_string(target, "host")?;
    let user = match target.get("user") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if !value.trim().is_empty() && !value.contains('\0') => {
            Some(value.trim().to_owned())
        }
        Some(_) => return Err("Agent Bridge SSH policy contains an invalid user".to_owned()),
    };
    let cwd = required_string(target, "cwd")?;
    if host.chars().any(char::is_whitespace) || host.contains(['\0', '@']) {
        return Err("Agent Bridge SSH policy contains an invalid host".to_owned());
    }
    if user
        .as_deref()
        .is_some_and(|value| value.chars().any(char::is_whitespace) || value.contains('@'))
    {
        return Err("Agent Bridge SSH policy contains an invalid user".to_owned());
    }
    if cwd.contains('\0') || cwd.trim().is_empty() {
        return Err("Agent Bridge SSH policy contains an invalid cwd".to_owned());
    }
    let port = match target.get("port") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let port = value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port != 0)
                .ok_or_else(|| "Agent Bridge SSH policy contains an invalid port".to_owned())?;
            Some(port)
        }
    };
    Ok(ClientExecutorCapability::ssh(
        capability_id,
        label,
        SshTarget {
            host: user.map_or_else(|| host.clone(), |user| format!("{user}@{host}")),
            cwd,
            port,
            ..SshTarget::default()
        },
        EXECUTOR_MAX_TIMEOUT_MS,
    ))
}

fn ensure_keys(object: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    if object.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err("Agent Bridge SSH policy contains an unknown field".to_owned())
    }
}

fn required_string(object: &serde_json::Map<String, Value>, field: &str) -> Result<String, String> {
    let value = object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
        .ok_or_else(|| format!("Agent Bridge SSH policy field {field} is invalid"))?;
    Ok(value.to_owned())
}

fn read_executor_invite_from_stdin() -> Result<String, String> {
    let mut reader = io::BufReader::new(io::stdin());
    let frame = read_bounded_line(&mut reader)
        .map_err(|error| format!("could not read Agent Bridge invite from stdin: {error}"))?
        .ok_or_else(|| "Agent Bridge invite from stdin is empty".to_owned())?
        .map_err(|()| "Agent Bridge invite is too long".to_owned())?;
    if frame.len() > muxdock_share_proto::INVITE_MAX_BYTES {
        return Err("Agent Bridge invite is too long".to_owned());
    }
    let invite = String::from_utf8(frame)
        .map_err(|_| "Agent Bridge invite from stdin is not valid UTF-8".to_owned())?;
    if invite.trim().is_empty() {
        return Err("Agent Bridge invite from stdin is empty".to_owned());
    }
    Ok(invite)
}

/// One encrypted incoming Agent Bridge message.
#[derive(Debug)]
pub enum Incoming {
    Capabilities(CapabilityAdvertisementV1),
    Request(ExecuteRequestV1),
    CapabilityRequest(CapabilityCallV1),
    Event(ExecutionEventV1),
    CapabilityEvent(CapabilityEventV1),
    Closed(String),
}

#[derive(Default)]
struct RouteSequences {
    values: HashMap<SealedRoute, u64>,
}

impl RouteSequences {
    fn next(&mut self, route: SealedRoute) -> Result<u64, String> {
        let next = self
            .values
            .get(&route)
            .copied()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or_else(|| "Agent Bridge route sequence exhausted".to_owned())?;
        self.values.insert(route, next);
        Ok(next)
    }
}

/// Host-side Broker transport. The Host Agent owns the room and sends requests.
pub struct HostTransport {
    socket: BridgeSocket,
    sid: SessionId,
    room_key: RoomKey,
    routes: RouteSequences,
    inbound: SequenceTracker,
    executor: Option<ClientId>,
    buffered: VecDeque<Message>,
}

impl HostTransport {
    /// Open a Bridge room and return its bearer invite.
    ///
    /// # Errors
    /// Returns a connection, protocol, invite, or Broker error.
    pub async fn open(broker: Url, policy: BrokerUrlPolicy) -> Result<(Self, Invite), String> {
        let broker = parse_broker_url(broker.as_str(), policy)
            .map_err(|error| format!("invalid Agent Bridge broker URL: {error}"))?;
        let mut socket = time::timeout(BRIDGE_CONNECT_TIMEOUT, connect_async(broker.as_str()))
            .await
            .map_err(|_| "Agent Bridge Broker connection timed out".to_owned())?
            .map_err(|error| format!("Agent Bridge Broker connection failed: {error}"))?
            .0;
        send_control(
            &mut socket,
            &ControlFrameV1::BridgeOpen {
                protocol_version: SHARE_PROTOCOL_VERSION,
            },
        )
        .await?;
        let (sid, token) = receive_open(&mut socket).await?;
        let room_key = RoomKey::generate().map_err(|_| "could not generate Bridge room key")?;
        let invite = Invite::new(broker, sid, token, room_key.clone(), None, policy)
            .map_err(|error| format!("could not build Agent Bridge invite: {error}"))?;
        Ok((
            Self {
                socket,
                sid,
                room_key,
                routes: RouteSequences::default(),
                inbound: SequenceTracker::default(),
                executor: None,
                buffered: VecDeque::new(),
            },
            invite,
        ))
    }

    /// Wait for and bind the single authenticated Client Executor.
    ///
    /// # Errors
    /// Returns a Broker close, error, malformed control, or wrong-room error.
    pub async fn wait_executor(&mut self) -> Result<ClientId, String> {
        loop {
            match receive_message_with_heartbeat(&mut self.socket).await? {
                Message::Text(text) => match control::decode(text.as_bytes())
                    .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
                {
                    ControlFrameV1::ViewerJoined { sid, client_id } if sid == self.sid => {
                        self.executor = Some(client_id);
                        return Ok(client_id);
                    }
                    ControlFrameV1::Closed { sid, reason } if sid == self.sid => {
                        return Err(format!("Agent Bridge room closed: {reason:?}"));
                    }
                    ControlFrameV1::Error { code } => {
                        return Err(format!("Agent Bridge Broker error: {code:?}"));
                    }
                    ControlFrameV1::Ping => {
                        send_control(&mut self.socket, &ControlFrameV1::Pong).await?;
                    }
                    _ => {}
                },
                Message::Close(_) => return Err("Agent Bridge Broker closed the room".to_owned()),
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) | Message::Ping(_) => {}
            }
        }
    }

    /// Wait for the Executor's encrypted capability advertisement and bind it
    /// to the Host-side request/result state machine.
    ///
    /// # Errors
    /// Returns a transport, authentication, capability, or room error.
    pub async fn bind_executor(&mut self) -> Result<HostSession, String> {
        let executor = match self.executor {
            Some(executor) => executor,
            None => self.wait_executor().await?,
        };
        match self.receive().await? {
            Incoming::Capabilities(capabilities) => HostSession::new(executor, capabilities)
                .map_err(|error| format!("invalid Client capabilities: {error}")),
            Incoming::Closed(reason) => Err(reason),
            Incoming::Event(_) => {
                Err("Agent Bridge received a result before capabilities".to_owned())
            }
            Incoming::Request(_) => Err("Agent Bridge Host received its own request".to_owned()),
            Incoming::CapabilityRequest(_) => {
                Err("Agent Bridge Host received its own capability request".to_owned())
            }
            Incoming::CapabilityEvent(_) => {
                Err("Agent Bridge received a capability result before binding".to_owned())
            }
        }
    }

    /// Send one request and wait for its correlated Host Agent tool result.
    ///
    /// A transport loss resolves the pending call as `Unknown`; it never
    /// silently retries a potentially side-effecting Client operation.
    ///
    /// # Errors
    /// Returns validation, protocol, authentication, or ordering errors. A
    /// normal Client failure is returned as [`ToolOutcome::Failed`].
    pub async fn execute(
        &mut self,
        session: &mut HostSession,
        request: ExecuteRequestV1,
    ) -> Result<ToolReply, String> {
        session
            .begin(&request)
            .map_err(|error| format!("Agent Bridge request rejected: {error}"))?;
        if let Err(error) = self.send_request(request).await {
            return session
                .disconnect()
                .ok_or_else(|| format!("Agent Bridge send failed: {error}"));
        }
        loop {
            match self.receive().await {
                Ok(Incoming::Event(event)) => {
                    if let Some(reply) = session
                        .receive(
                            self.executor
                                .ok_or_else(|| "Executor is not bound".to_owned())?,
                            &event,
                        )
                        .map_err(|error| format!("Agent Bridge result rejected: {error}"))?
                    {
                        return Ok(reply);
                    }
                }
                Ok(Incoming::Closed(_)) | Err(_) => {
                    return session
                        .disconnect()
                        .ok_or_else(|| "Agent Bridge closed without a pending result".to_owned());
                }
                Ok(Incoming::Capabilities(_)) => {
                    return Err("Agent Bridge received duplicate capabilities".to_owned());
                }
                Ok(Incoming::Request(_)) => {
                    return Err("Agent Bridge Host received its own request".to_owned());
                }
                Ok(Incoming::CapabilityRequest(_)) => {
                    return Err("Agent Bridge Host received its own capability request".to_owned());
                }
                Ok(Incoming::CapabilityEvent(_)) => {
                    return Err("Agent Bridge received an unexpected capability result".to_owned());
                }
            }
        }
    }

    /// Send one typed capability operation and await its terminal event.
    pub async fn execute_capability_call(
        &mut self,
        session: &mut HostSession,
        call: CapabilityCallV1,
    ) -> Result<CapabilityEventV1, String> {
        session
            .begin_call(&call)
            .map_err(|error| format!("Agent Bridge capability call rejected: {error}"))?;
        self.send_capability_call(call).await?;
        loop {
            match self.receive().await? {
                Incoming::CapabilityEvent(event) => {
                    if let Some(event) = session
                        .receive_call(
                            self.executor
                                .ok_or_else(|| "Executor is not bound".to_owned())?,
                            &event,
                        )
                        .map_err(|error| {
                            format!("Agent Bridge capability result rejected: {error}")
                        })?
                    {
                        return Ok(event);
                    }
                }
                Incoming::Closed(reason) => return Err(reason),
                Incoming::Capabilities(_) | Incoming::Request(_) | Incoming::Event(_) => {
                    return Err("Agent Bridge received an unexpected payload".to_owned());
                }
                Incoming::CapabilityRequest(_) => {
                    return Err("Agent Bridge Host received its own capability request".to_owned());
                }
            }
        }
    }

    /// Execute a provider-neutral Host Agent tool call and return its result.
    ///
    /// Provider adapters use this boundary instead of handling Broker frames,
    /// route sequences, or encrypted payloads themselves.
    ///
    /// # Errors
    /// Returns request validation, transport, authentication, ordering, or
    /// unknown-result errors. A normal Client process failure is a successful
    /// `ToolResult` with `Failed` status.
    pub async fn execute_tool_call(
        &mut self,
        session: &mut HostSession,
        call: ToolCall,
    ) -> Result<ToolResult, String> {
        let reply = self.execute(session, call.into_request()).await?;
        Ok(ToolResult::from_reply(reply))
    }

    /// Handle one MCP JSON-RPC `tools/call` request using this Bridge room.
    ///
    /// # Errors
    /// Returns a JSON-RPC protocol error as a string when parsing or transport
    /// fails. Normal Client execution failures remain MCP `isError` results.
    pub async fn execute_mcp_call(
        &mut self,
        session: &mut HostSession,
        session_run_id: &str,
        request: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let call = agent_bridge_mcp::parse_tools_call_with_run_id(request, Some(session_run_id))?;
        let id = call.jsonrpc_id.clone();
        let result = self.execute_tool_call(session, call.call).await?;
        Ok(agent_bridge_mcp::render_tools_result(&id, &result))
    }

    /// Send one capability-scoped request to the bound Executor.
    ///
    /// # Errors
    /// Returns a validation, encryption, or socket error.
    pub async fn send_request(&mut self, request: ExecuteRequestV1) -> Result<(), String> {
        let target_client_id = self
            .executor
            .ok_or_else(|| "Agent Bridge Executor is not connected".to_owned())?;
        let payload = SealedPayloadV1::ExecutionRequest {
            request: Box::new(request),
        };
        let metadata = RouteMetadataV1::ExecutionRequest { target_client_id };
        self.send_sealed(metadata, payload).await
    }

    /// Send one typed non-command capability call to the bound Executor.
    pub async fn send_capability_call(&mut self, call: CapabilityCallV1) -> Result<(), String> {
        let target_client_id = self
            .executor
            .ok_or_else(|| "Agent Bridge Executor is not connected".to_owned())?;
        self.send_sealed(
            RouteMetadataV1::CapabilityRequest { target_client_id },
            SealedPayloadV1::CapabilityRequest {
                call: Box::new(call),
            },
        )
        .await
    }

    /// Receive one capability advertisement or execution result from Client.
    ///
    /// # Errors
    /// Returns a protocol, authentication, ordering, or socket error.
    pub async fn receive(&mut self) -> Result<Incoming, String> {
        loop {
            let message = if let Some(message) = self.buffered.pop_front() {
                message
            } else {
                receive_message_with_heartbeat(&mut self.socket).await?
            };
            match message {
                Message::Text(text) => match control::decode(text.as_bytes())
                    .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
                {
                    ControlFrameV1::Closed { sid, reason } if sid == self.sid => {
                        return Ok(Incoming::Closed(format!("room closed: {reason:?}")));
                    }
                    ControlFrameV1::Ping => {
                        send_control(&mut self.socket, &ControlFrameV1::Pong).await?;
                    }
                    ControlFrameV1::Error { code } => {
                        return Err(format!("Agent Bridge Broker error: {code:?}"));
                    }
                    _ => {}
                },
                Message::Binary(frame) => {
                    let envelope = sealed::decode(&frame)
                        .map_err(|_| "Agent Bridge received invalid encrypted data".to_owned())?;
                    let payload = sealed::open(
                        &self.room_key,
                        self.sid,
                        Recipient::Host,
                        &mut self.inbound,
                        &envelope,
                    )
                    .map_err(|_| "Agent Bridge encrypted data authentication failed".to_owned())?;
                    return match payload {
                        SealedPayloadV1::ExecutionCapabilities { advertisement } => {
                            Ok(Incoming::Capabilities(*advertisement))
                        }
                        SealedPayloadV1::ExecutionEvent { event } => Ok(Incoming::Event(*event)),
                        SealedPayloadV1::CapabilityEvent { event } => {
                            Ok(Incoming::CapabilityEvent(*event))
                        }
                        _ => Err("Agent Bridge Host received an unexpected payload".to_owned()),
                    };
                }
                Message::Close(_) => return Ok(Incoming::Closed("Broker disconnected".to_owned())),
                Message::Pong(_) | Message::Frame(_) | Message::Ping(_) => {}
            }
        }
    }

    /// Touch the Broker room while the desktop waits for its local MCP
    /// attachment. No read is performed here; the regular receive path owns
    /// protocol frames once an MCP session is attached.
    pub(crate) async fn send_heartbeat(&mut self) -> Result<(), String> {
        send_control(&mut self.socket, &ControlFrameV1::Ping).await
    }

    /// Confirm that the Broker still has the Bridge room. A control ping is
    /// independent of the pending tool request, so MCP can revoke stale
    /// capability listings after the Executor disconnects.
    async fn check_alive(&mut self) -> Result<bool, String> {
        send_control(&mut self.socket, &ControlFrameV1::Ping).await?;
        loop {
            let message = receive_message_with_heartbeat(&mut self.socket).await?;
            match &message {
                Message::Pong(_) => return Ok(true),
                Message::Ping(payload) => {
                    send_ws(&mut self.socket, Message::Pong(payload.clone())).await?;
                }
                Message::Text(text) => match control::decode(text.as_bytes()) {
                    Ok(ControlFrameV1::Pong) => return Ok(true),
                    Ok(ControlFrameV1::Ping) => {
                        send_control(&mut self.socket, &ControlFrameV1::Pong).await?;
                    }
                    Ok(ControlFrameV1::Closed { sid, .. }) if sid == self.sid => {
                        return Ok(false);
                    }
                    _ => {}
                },
                Message::Close(_) => return Ok(false),
                Message::Binary(_) | Message::Frame(_) => {
                    self.buffered.push_back(message);
                }
            }
        }
    }

    /// Close the Bridge room without affecting any terminal session.
    pub async fn close(&mut self) -> Result<(), String> {
        send_control(
            &mut self.socket,
            &ControlFrameV1::HostClose { sid: self.sid },
        )
        .await
    }

    async fn send_sealed(
        &mut self,
        metadata: RouteMetadataV1,
        payload: SealedPayloadV1,
    ) -> Result<(), String> {
        let sequence = self.routes.next(metadata.route())?;
        let envelope = sealed::seal(
            &self.room_key,
            self.sid,
            SenderId::Host,
            sequence,
            metadata,
            &payload,
        )
        .map_err(|_| "could not encrypt Agent Bridge request".to_owned())?;
        let frame = sealed::encode(&envelope)
            .map_err(|_| "could not encode Agent Bridge request".to_owned())?;
        send_ws(&mut self.socket, Message::Binary(frame.into())).await
    }
}

/// Client-side Broker transport for one Executor.
pub struct ExecutorTransport {
    socket: BridgeSocket,
    sid: SessionId,
    client_id: ClientId,
    room_key: RoomKey,
    routes: RouteSequences,
    inbound: SequenceTracker,
}

impl ExecutorTransport {
    /// Join an Agent Bridge invite and wait until the Broker marks this Executor active.
    ///
    /// # Errors
    /// Returns invite, connection, protocol, authentication, or room errors.
    pub async fn join(invite: Invite) -> Result<Self, String> {
        let sid = invite.session_id();
        let room_key = invite.room_key().clone();
        let mut socket = time::timeout(
            BRIDGE_CONNECT_TIMEOUT,
            connect_async(invite.broker_request_url().as_str()),
        )
        .await
        .map_err(|_| "Agent Bridge Broker connection timed out".to_owned())?
        .map_err(|error| format!("Agent Bridge Broker connection failed: {error}"))?
        .0;
        send_control(
            &mut socket,
            &ControlFrameV1::BridgeJoin {
                protocol_version: SHARE_PROTOCOL_VERSION,
                sid,
                token: invite.join_token().clone(),
            },
        )
        .await?;
        let client_id = receive_join(&mut socket, sid).await?;
        Ok(Self {
            socket,
            sid,
            client_id,
            room_key,
            routes: RouteSequences::default(),
            inbound: SequenceTracker::default(),
        })
    }

    /// Send the Client-owned capability advertisement to Host.
    pub async fn send_capabilities(
        &mut self,
        advertisement: CapabilityAdvertisementV1,
    ) -> Result<(), String> {
        self.send_sealed(
            RouteMetadataV1::ExecutionCapabilities,
            SealedPayloadV1::ExecutionCapabilities {
                advertisement: Box::new(advertisement),
            },
        )
        .await
    }

    /// Send a started/output/finished event to Host.
    pub async fn send_event(&mut self, event: ExecutionEventV1) -> Result<(), String> {
        self.send_sealed(
            RouteMetadataV1::ExecutionEvent,
            SealedPayloadV1::ExecutionEvent {
                event: Box::new(event),
            },
        )
        .await
    }

    /// Receive a capability-scoped request from Host.
    pub async fn receive(&mut self) -> Result<Incoming, String> {
        loop {
            match receive_message_with_heartbeat(&mut self.socket).await? {
                Message::Text(text) => match control::decode(text.as_bytes())
                    .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
                {
                    ControlFrameV1::Closed { sid, reason } if sid == self.sid => {
                        return Ok(Incoming::Closed(format!("room closed: {reason:?}")));
                    }
                    ControlFrameV1::Ping => {
                        send_control(&mut self.socket, &ControlFrameV1::Pong).await?;
                    }
                    ControlFrameV1::Error { code } => {
                        return Err(format!("Agent Bridge Broker error: {code:?}"));
                    }
                    _ => {}
                },
                Message::Binary(frame) => {
                    let envelope = sealed::decode(&frame)
                        .map_err(|_| "Agent Bridge received invalid encrypted data".to_owned())?;
                    let payload = sealed::open(
                        &self.room_key,
                        self.sid,
                        Recipient::Joiner(self.client_id),
                        &mut self.inbound,
                        &envelope,
                    )
                    .map_err(|_| "Agent Bridge encrypted data authentication failed".to_owned())?;
                    return match payload {
                        SealedPayloadV1::ExecutionRequest { request } => {
                            Ok(Incoming::Request(*request))
                        }
                        SealedPayloadV1::CapabilityRequest { call } => {
                            Ok(Incoming::CapabilityRequest(*call))
                        }
                        _ => Err("Agent Bridge Executor received an unexpected payload".to_owned()),
                    };
                }
                Message::Close(_) => return Ok(Incoming::Closed("Broker disconnected".to_owned())),
                Message::Pong(_) | Message::Frame(_) | Message::Ping(_) => {}
            }
        }
    }

    pub async fn close(&mut self) -> Result<(), String> {
        send_ws(&mut self.socket, Message::Close(None)).await
    }

    /// Send one terminal typed capability event to the Host.
    pub async fn send_capability_event(&mut self, event: CapabilityEventV1) -> Result<(), String> {
        self.send_sealed(
            RouteMetadataV1::CapabilityEvent,
            SealedPayloadV1::CapabilityEvent {
                event: Box::new(event),
            },
        )
        .await
    }

    async fn send_sealed(
        &mut self,
        metadata: RouteMetadataV1,
        payload: SealedPayloadV1,
    ) -> Result<(), String> {
        let sequence = self.routes.next(metadata.route())?;
        let envelope = sealed::seal(
            &self.room_key,
            self.sid,
            SenderId::Joiner(self.client_id),
            sequence,
            metadata,
            &payload,
        )
        .map_err(|_| "could not encrypt Agent Bridge event".to_owned())?;
        let frame = sealed::encode(&envelope)
            .map_err(|_| "could not encode Agent Bridge event".to_owned())?;
        send_ws(&mut self.socket, Message::Binary(frame.into())).await
    }
}

/// Run the Client Executor loop for one Bridge room.
///
/// The loop advertises Client capabilities once, then turns each authenticated
/// Host request into bounded PTY events. It stops when the Broker closes the
/// room; it never retries a request after an unknown transport outcome.
///
/// # Errors
/// Returns the first transport or planning error. A process-level failure is
/// represented as a terminal `Failed` event by the planner and remains on the
/// wire for Host Agent correlation.
pub async fn run_executor_loop(
    mut transport: ExecutorTransport,
    mut planner: ClientExecutorPlanner,
    timeout: Duration,
) -> Result<(), String> {
    transport
        .send_capabilities(planner.advertisement().clone())
        .await?;
    loop {
        match transport.receive().await? {
            Incoming::Request(request) => {
                let request_timeout = Duration::from_millis(request.timeout_ms);
                let effective_timeout = timeout.min(request_timeout);
                let events = match planner.execute(&request, effective_timeout) {
                    Ok(events) => events,
                    Err(error) => vec![planner.failure_event(&request, &error)],
                };
                for event in events {
                    transport.send_event(event).await?;
                }
            }
            Incoming::CapabilityRequest(call) => {
                transport
                    .send_capability_event(CapabilityEventV1::Started {
                        request_id: call.request_id.clone(),
                        run_id: call.run_id.clone(),
                        operation: call.operation,
                    })
                    .await?;
                let event = match planner.execute_capability_call(&call) {
                    Ok(event) => event,
                    Err(error) => CapabilityEventV1::Failed {
                        request_id: call.request_id.clone(),
                        run_id: call.run_id.clone(),
                        operation: call.operation,
                        code: muxdock_share_proto::execution::ExecutionErrorCodeV1::InvalidRequest,
                        message: error.to_string(),
                    },
                };
                transport.send_capability_event(event).await?;
            }
            Incoming::Closed(_) => return Ok(()),
            Incoming::Capabilities(_) | Incoming::Event(_) | Incoming::CapabilityEvent(_) => {
                return Err("Client Executor received an unexpected Host payload".to_owned());
            }
        }
    }
}

/// Serve one Host-side MCP session over bounded newline-delimited JSON-RPC.
///
/// The caller owns an already opened [`HostTransport`]. This function binds
/// its single Executor concurrently with the MCP handshake, keeps stdout
/// protocol-only, serializes tool calls through one pending HostSession, and
/// returns on EOF or a transport failure.
///
/// # Errors
/// Returns an I/O or transport error after emitting any representable JSON-RPC
/// error response. Oversized/malformed requests are connection-local errors.
pub async fn serve_mcp_stdio<R, W>(
    mut host: HostTransport,
    mut host_session: Option<HostSession>,
    run_id: impl Into<String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
{
    let (sender, mut receiver) = tokio::sync::mpsc::channel(16);
    std::thread::Builder::new()
        .name("muxdock-agent-bridge-mcp-stdin".into())
        .spawn(move || read_mcp_stdin(reader, &sender))
        .map_err(|error| format!("MCP stdin worker failed: {error}"))?;
    let writer = Arc::new(std::sync::Mutex::new(writer));
    let mut mcp = McpHostSession::new(run_id);
    // A desktop-owned Host may already have authenticated and bound its
    // Executor before attaching the local Agent stdio stream. Preserve that
    // session; only the headless CLI enters this pre-bind loop.
    if host_session.is_none() {
        let mut bind_executor = Box::pin(host.bind_executor());
        loop {
            let input = tokio::select! {
                bound = &mut bind_executor => {
                    host_session = Some(bound?);
                    eprintln!("[agent-bridge-mcp] Client Executor connected");
                    break;
                }
                input = receiver.recv() => input,
            };
            let Some(input) = input else {
                return Ok(());
            };
            let request = match input {
                StdioInput::Json(request) => request,
                StdioInput::Response(response) => {
                    write_mcp_response(&writer, &response)?;
                    continue;
                }
            };
            if request.get("method").and_then(serde_json::Value::as_str) == Some("tools/call") {
                let id = request
                    .get("id")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                write_mcp_response(
                    &writer,
                    &mcp_error(&id, -32003, "Client Executor is not connected"),
                )?;
                continue;
            }
            match mcp.handle(&request, None) {
                Ok(McpAction::Ignore) => {}
                Ok(McpAction::Reply(response)) => write_mcp_response(&writer, &response)?,
                Ok(McpAction::ToolCall(_)) => {
                    unreachable!("tools/call is rejected before binding")
                }
                Ok(McpAction::CapabilityCall(_)) => {
                    unreachable!("file tools are rejected before binding")
                }
                Err(response) => write_mcp_response(&writer, &response)?,
            }
        }
        drop(bind_executor);
    }
    write_mcp_response(
        &writer,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }),
    )?;
    while let Some(input) = receiver.recv().await {
        let request = match input {
            StdioInput::Json(request) => request,
            StdioInput::Response(response) => {
                write_mcp_response(&writer, &response)?;
                continue;
            }
        };
        if host_session.is_some()
            && request.get("method").and_then(serde_json::Value::as_str) == Some("tools/list")
            && !host.check_alive().await.unwrap_or(false)
        {
            host_session = None;
        }
        match mcp.handle(
            &request,
            host_session.as_ref().map(HostSession::capabilities),
        ) {
            Ok(McpAction::Ignore) => {}
            Ok(McpAction::Reply(response)) => write_mcp_response(&writer, &response)?,
            Ok(McpAction::ToolCall(call)) => {
                let id = call.jsonrpc_id.clone();
                let host_session = host_session
                    .as_mut()
                    .ok_or_else(|| "Client Executor is not connected".to_owned())?;
                match host.execute_tool_call(host_session, call.call).await {
                    Ok(result) => {
                        let response = mcp
                            .complete(&result)
                            .map_err(|error| format!("MCP completion failed: {error}"))?;
                        write_mcp_response(&writer, &response)?;
                    }
                    Err(error) => {
                        write_mcp_response(&writer, &mcp_error(&id, -32001, &error))?;
                        return Err(error);
                    }
                }
            }
            Ok(McpAction::CapabilityCall(call)) => {
                let id = call.jsonrpc_id.clone();
                let host_session = host_session
                    .as_mut()
                    .ok_or_else(|| "Client Executor is not connected".to_owned())?;
                match host.execute_capability_call(host_session, call.call).await {
                    Ok(event) => {
                        let response = mcp.complete_capability(&event).map_err(|error| {
                            format!("MCP capability completion failed: {error}")
                        })?;
                        write_mcp_response(&writer, &response)?;
                    }
                    Err(error) => {
                        write_mcp_response(&writer, &mcp_error(&id, -32001, &error))?;
                        return Err(error);
                    }
                }
            }
            Err(response) => write_mcp_response(&writer, &response)?,
        }
    }
    let _ = host.close().await;
    Ok(())
}

enum StdioInput {
    Json(serde_json::Value),
    Response(serde_json::Value),
}

fn read_mcp_stdin<R: BufRead>(mut reader: R, sender: &tokio::sync::mpsc::Sender<StdioInput>) {
    loop {
        let frame = match read_bounded_line(&mut reader) {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(()))) => {
                let _ = sender.blocking_send(StdioInput::Response(mcp_error(
                    &serde_json::Value::Null,
                    -32600,
                    "MCP input frame exceeds limit",
                )));
                continue;
            }
            Ok(None) | Err(_) => return,
        };
        if frame.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&frame) else {
            let _ = sender.blocking_send(StdioInput::Response(mcp_error(
                &serde_json::Value::Null,
                -32700,
                "invalid JSON-RPC input",
            )));
            continue;
        };
        if sender.blocking_send(StdioInput::Json(value)).is_err() {
            return;
        }
    }
}

fn read_bounded_line(reader: &mut impl BufRead) -> io::Result<Option<Result<Vec<u8>, ()>>> {
    let mut frame = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if frame.is_empty() && !oversized {
                return Ok(None);
            }
            return Ok(Some(Err(())));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if !oversized {
            if frame.len().saturating_add(take) > MCP_INPUT_MAX_BYTES {
                oversized = true;
                frame.clear();
            } else {
                frame.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(if oversized { Err(()) } else { Ok(frame) }));
        }
    }
}

fn write_mcp_response(
    writer: &Arc<std::sync::Mutex<impl Write>>,
    response: &serde_json::Value,
) -> Result<(), String> {
    let encoded = serde_json::to_string(&response)
        .map_err(|_| "MCP response serialization failed".to_owned())?;
    let encoded = if encoded.len() <= MCP_OUTPUT_MAX_BYTES {
        encoded
    } else {
        serde_json::to_string(&mcp_error(
            &serde_json::Value::Null,
            -32603,
            "MCP response exceeds limit",
        ))
        .map_err(|_| "MCP error serialization failed".to_owned())?
    };
    let mut writer = writer
        .lock()
        .map_err(|_| "MCP stdout writer is unavailable".to_owned())?;
    writeln!(writer, "{encoded}").map_err(|error| format!("MCP stdout write failed: {error}"))?;
    writer
        .flush()
        .map_err(|error| format!("MCP stdout flush failed: {error}"))
}

fn mcp_error(id: &serde_json::Value, code: i64, message: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0", "id": id,
        "error": {"code": code, "message": message}
    })
}

async fn send_control(socket: &mut BridgeSocket, frame: &ControlFrameV1) -> Result<(), String> {
    let bytes = control::encode(frame).map_err(|_| "could not encode Agent Bridge control")?;
    send_ws(socket, Message::Text(bytes.into())).await
}

async fn send_ws(socket: &mut BridgeSocket, message: Message) -> Result<(), String> {
    socket
        .send(message)
        .await
        .map_err(|error| format!("Agent Bridge Broker write failed: {error}"))
}

async fn receive_message(socket: &mut BridgeSocket) -> Result<Message, String> {
    loop {
        let message = socket
            .next()
            .await
            .ok_or_else(|| "Agent Bridge Broker closed the socket".to_owned())?
            .map_err(|error| format!("Agent Bridge Broker read failed: {error}"))?;
        if let Message::Ping(payload) = message {
            send_ws(socket, Message::Pong(payload)).await?;
            continue;
        }
        return Ok(message);
    }
}

/// Receive one Broker frame while periodically touching the room's activity
/// timestamp. The timeout only cancels the pending read; it never resolves a
/// command or retries an operation. A control Ping is authenticated by the
/// Broker and its Pong is consumed by the normal receive loops.
async fn receive_message_with_heartbeat(socket: &mut BridgeSocket) -> Result<Message, String> {
    loop {
        match time::timeout(BRIDGE_HEARTBEAT_INTERVAL, receive_message(socket)).await {
            Ok(message) => return message,
            Err(_) => send_control(socket, &ControlFrameV1::Ping).await?,
        }
    }
}

async fn receive_open(
    socket: &mut BridgeSocket,
) -> Result<(SessionId, muxdock_share_proto::ids::JoinToken), String> {
    match receive_message_with_heartbeat(socket).await? {
        Message::Text(text) => match control::decode(text.as_bytes())
            .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
        {
            ControlFrameV1::HostOpenOk { sid, token, .. } => Ok((sid, token)),
            ControlFrameV1::Error { code } => {
                Err(format!("Agent Bridge room creation failed: {code:?}"))
            }
            _ => Err("Agent Bridge Broker sent an unexpected room response".to_owned()),
        },
        _ => Err("Agent Bridge Broker sent an unexpected room response".to_owned()),
    }
}

async fn receive_join(socket: &mut BridgeSocket, sid: SessionId) -> Result<ClientId, String> {
    let client_id = match receive_message_with_heartbeat(socket).await? {
        Message::Text(text) => match control::decode(text.as_bytes())
            .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
        {
            ControlFrameV1::JoinOk {
                sid: joined_sid,
                client_id,
                ..
            } if joined_sid == sid => client_id,
            ControlFrameV1::Error { code } => {
                return Err(format!("Agent Bridge join failed: {code:?}"));
            }
            _ => return Err("Agent Bridge Broker sent an unexpected join response".to_owned()),
        },
        _ => return Err("Agent Bridge Broker sent an unexpected join response".to_owned()),
    };
    loop {
        match receive_message_with_heartbeat(socket).await? {
            Message::Text(text) => match control::decode(text.as_bytes())
                .map_err(|_| "Agent Bridge Broker sent invalid control data".to_owned())?
            {
                ControlFrameV1::PresenceChanged {
                    sid: presence_sid,
                    clients,
                } if presence_sid == sid
                    && clients.iter().any(|client| {
                        client.client_id == client_id && client.phase == JoinerPhase::Active
                    }) =>
                {
                    return Ok(client_id);
                }
                ControlFrameV1::Error { code } => {
                    return Err(format!("Agent Bridge join failed: {code:?}"));
                }
                ControlFrameV1::Ping => send_control(socket, &ControlFrameV1::Pong).await?,
                _ => {}
            },
            Message::Close(_) => return Err("Agent Bridge Broker closed during join".to_owned()),
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) | Message::Ping(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::unwrap_used)]

    use super::*;
    use muxdock_broker::{config::BrokerConfig, server};
    use muxdock_platform::client_executor::{
        ClientExecutorCapability, ClientExecutorPlanner, ClientExecutorTarget,
    };
    use serde_json::json;
    use std::ffi::OsString;
    use tempfile::tempdir;
    use tokio::{net::TcpListener, task::JoinHandle};

    fn policy_args() -> [OsString; 2] {
        [
            EXECUTOR_POLICY_ARG.into(),
            std::env::temp_dir()
                .join("muxdock-agent-bridge-policy.json")
                .into_os_string(),
        ]
    }

    #[test]
    fn executor_cli_requires_an_explicit_workspace_and_invite() {
        assert!(parse_executor_cli(&[]).unwrap().is_none());
        assert!(parse_executor_cli(&[EXECUTOR_ARG.into()]).is_err());
        assert!(parse_executor_cli(&[EXECUTOR_ARG.into(), "invite".into(),]).is_err());
        assert!(
            parse_executor_cli(&[
                EXECUTOR_ARG.into(),
                "invite".into(),
                EXECUTOR_WORKSPACE_ARG.into(),
                "relative".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn executor_cli_keeps_bearer_input_on_stdin_when_requested() {
        let mut args = vec![
            EXECUTOR_ARG.into(),
            EXECUTOR_INVITE_STDIN.into(),
            EXECUTOR_WORKSPACE_ARG.into(),
            std::env::temp_dir().into_os_string(),
        ];
        args.extend(policy_args());
        let config = parse_executor_cli(&args).unwrap().unwrap();
        assert!(matches!(config.invite, ExecutorInviteSource::Stdin));
        assert_eq!(config.policy, BrokerUrlPolicy::Production);
    }

    #[test]
    fn executor_cli_loopback_policy_is_explicit_and_unknown_flags_fail() {
        let mut args = vec![
            EXECUTOR_ARG.into(),
            "invite".into(),
            EXECUTOR_WORKSPACE_ARG.into(),
            std::env::temp_dir().into_os_string(),
            EXECUTOR_LOOPBACK_ARG.into(),
        ];
        args.extend(policy_args());
        let config = parse_executor_cli(&args).unwrap().unwrap();
        assert_eq!(config.policy, BrokerUrlPolicy::LoopbackDevelopment);
        assert!(
            parse_executor_cli(&[
                EXECUTOR_ARG.into(),
                "invite".into(),
                EXECUTOR_WORKSPACE_ARG.into(),
                std::env::temp_dir().into_os_string(),
                "--agent-bridge-executor-extra".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn executor_cli_accepts_ssh_policy_without_exposing_credentials() {
        let mut args = vec![
            EXECUTOR_ARG.into(),
            "invite".into(),
            EXECUTOR_SSH_POLICY_ARG.into(),
            std::env::temp_dir()
                .join("muxdock-agent-bridge-ssh.json")
                .into_os_string(),
        ];
        args.extend(policy_args());
        let config = parse_executor_cli(&args).unwrap().unwrap();
        assert!(config.workspace.is_none());
        assert!(config.ssh_policy.is_some());
    }

    #[test]
    fn ssh_policy_requires_version_and_rejects_unknown_fields() {
        let valid = br#"{"version":1,"targets":[{"capability_id":"lan","label":"LAN","host":"box","user":"bob","cwd":"/srv/app","port":2222}]}"#;
        let capabilities = parse_ssh_policy(valid).unwrap();
        assert_eq!(capabilities.len(), 1);
        let ClientExecutorTarget::SshTarget { target } = &capabilities[0].target else {
            panic!("expected SSH target")
        };
        assert_eq!(target.host, "bob@box");
        assert_eq!(target.port, Some(2222));
        let unknown = br#"{"version":1,"targets":[],"credentials":"secret"}"#;
        assert!(parse_ssh_policy(unknown).is_err());
    }

    struct TestBroker(JoinHandle<std::io::Result<()>>);
    impl Drop for TestBroker {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn broker() -> (TestBroker, Url) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 1;
        let task = tokio::spawn(server::serve(listener, config));
        (
            TestBroker(task),
            Url::parse(&format!("ws://{address}/ws")).unwrap(),
        )
    }

    async fn short_idle_broker() -> (TestBroker, Url) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 1;
        config.limits.bootstrap_timeout_seconds = 1;
        config.limits.room_idle_timeout_seconds = 1;
        let task = tokio::spawn(server::serve(listener, config));
        (
            TestBroker(task),
            Url::parse(&format!("ws://{address}/ws")).unwrap(),
        )
    }

    #[tokio::test]
    async fn heartbeat_keeps_a_short_idle_bridge_room_alive_while_waiting() {
        let (_broker, url) = short_idle_broker().await;
        let (host, invite) = HostTransport::open(url, BrokerUrlPolicy::LoopbackDevelopment)
            .await
            .unwrap();
        let invite_text = invite.to_invite_string();
        let host_wait = tokio::spawn(async move {
            let mut host = host;
            host.wait_executor().await
        });
        tokio::time::sleep(Duration::from_millis(1_300)).await;
        let executor = ExecutorTransport::join(
            Invite::parse_with_policy(
                invite_text.expose_secret(),
                BrokerUrlPolicy::LoopbackDevelopment,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(host_wait.await.unwrap().is_ok());
        drop(executor);
    }

    #[tokio::test]
    async fn host_and_executor_transport_round_trip_encrypted_bridge_messages() {
        let (_broker, url) = broker().await;
        let (mut host, invite) = HostTransport::open(url, BrokerUrlPolicy::LoopbackDevelopment)
            .await
            .unwrap();
        let invite_text = invite.to_invite_string();
        let mut executor = ExecutorTransport::join(
            Invite::parse_with_policy(
                invite_text.expose_secret(),
                BrokerUrlPolicy::LoopbackDevelopment,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let (client_result, _client_id) = tokio::join!(
            executor.send_capabilities(CapabilityAdvertisementV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                generation: 1,
                capabilities: Vec::new(),
            }),
            host.wait_executor(),
        );
        client_result.unwrap();
        let incoming = host.receive().await.unwrap();
        assert!(matches!(incoming, Incoming::Capabilities(_)));
    }

    #[tokio::test]
    async fn executor_loop_runs_a_client_pty_after_a_host_request() {
        let (_broker, url) = broker().await;
        let (mut host, invite) = HostTransport::open(url, BrokerUrlPolicy::LoopbackDevelopment)
            .await
            .unwrap();
        let invite_text = invite.to_invite_string();
        let executor = ExecutorTransport::join(
            Invite::parse_with_policy(
                invite_text.expose_secret(),
                BrokerUrlPolicy::LoopbackDevelopment,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let root = tempdir().unwrap();
        #[cfg(windows)]
        let argv = vec![
            "cmd.exe".to_owned(),
            "/C".to_owned(),
            "echo bridge".to_owned(),
        ];
        #[cfg(not(windows))]
        let argv = vec!["sh".to_owned(), "-c".to_owned(), "printf bridge".to_owned()];
        let planner = ClientExecutorPlanner::new_with_policy(
            vec![
                ClientExecutorCapability::local("workspace", "test workspace", root.path(), 30_000)
                    .unwrap(),
            ],
            muxdock_platform::client_executor::ClientExecutorPolicy {
                version: 1,
                commands: vec![
                    muxdock_platform::client_executor::ClientExecutorCommandRule {
                        capability_id: "workspace".to_owned(),
                        argv: argv.clone(),
                        cwd_relative: String::new(),
                        max_timeout_ms: 30_000,
                    },
                ],
            },
        )
        .unwrap();
        let executor_task = tokio::spawn(run_executor_loop(
            executor,
            planner,
            Duration::from_secs(30),
        ));
        let mut host_session = host.bind_executor().await.unwrap();
        let reply = host
            .execute_mcp_call(
                &mut host_session,
                "runtime-bridge-run",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "tools/call",
                    "params": {
                        "name": muxdock_core::agent_bridge_mcp::TOOL_NAME,
                        "arguments": {
                            "capability_id": "workspace",
                            "cwd_relative": "",
                            "argv": argv,
                            "timeout_ms": 30_000
                        }
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(
            reply["result"]["isError"], false,
            "bridge run reply: {reply}"
        );
        let result_text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(result_text.contains("bridge"));
        let rejected = host
            .execute_mcp_call(
                &mut host_session,
                "runtime-bridge-run",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 8,
                    "method": "tools/call",
                    "params": {
                        "name": muxdock_core::agent_bridge_mcp::TOOL_NAME,
                        "arguments": {
                            "capability_id": "workspace",
                            "cwd_relative": "missing-directory",
                            "argv": argv,
                            "timeout_ms": 30_000
                        }
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(rejected["id"], 8);
        assert_eq!(rejected["result"]["isError"], true);
        assert!(
            rejected["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("execution failed")
        );
        host.close().await.unwrap();
        assert!(executor_task.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn capability_transport_round_trips_a_local_file_read_and_write() {
        let (_broker, url) = broker().await;
        let (mut host, invite) = HostTransport::open(url, BrokerUrlPolicy::LoopbackDevelopment)
            .await
            .unwrap();
        let invite_text = invite.to_invite_string();
        let mut executor = ExecutorTransport::join(
            Invite::parse_with_policy(
                invite_text.expose_secret(),
                BrokerUrlPolicy::LoopbackDevelopment,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("read.txt"), b"hello").unwrap();
        let planner = ClientExecutorPlanner::new_with_policies(
            vec![ClientExecutorCapability {
                capability: muxdock_share_proto::execution::ExecutionCapabilityV1 {
                    capability_id: "workspace".into(),
                    kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                    label: "workspace".into(),
                    operations: vec![
                        muxdock_share_proto::execution::ExecutionOperationV1::ReadFile,
                        muxdock_share_proto::execution::ExecutionOperationV1::WriteFile,
                    ],
                    max_timeout_ms: 5_000,
                },
                target: ClientExecutorTarget::LocalWorkspace {
                    root: std::fs::canonicalize(root.path()).unwrap(),
                },
            }],
            muxdock_platform::client_executor::ClientExecutorPolicy::deny_all(),
            muxdock_platform::client_executor::ClientExecutorFilePolicy {
                version: 1,
                files: vec![
                    muxdock_platform::client_executor::ClientExecutorFileRule {
                        capability_id: "workspace".into(),
                        operation: muxdock_share_proto::execution::ExecutionOperationV1::ReadFile,
                        path_relative: "read.txt".into(),
                        max_bytes: 16,
                        allow_overwrite: false,
                        max_timeout_ms: 5_000,
                    },
                    muxdock_platform::client_executor::ClientExecutorFileRule {
                        capability_id: "workspace".into(),
                        operation: muxdock_share_proto::execution::ExecutionOperationV1::WriteFile,
                        path_relative: "written.txt".into(),
                        max_bytes: 32,
                        allow_overwrite: false,
                        max_timeout_ms: 5_000,
                    },
                ],
            },
        )
        .unwrap();
        let capabilities = planner.advertisement().clone();
        let (client_result, _client_id) = tokio::join!(
            executor.send_capabilities(capabilities),
            host.wait_executor(),
        );
        client_result.unwrap();
        let mut session = host.bind_executor().await.unwrap();
        let executor_task = tokio::spawn(async move {
            let mut planner = planner;
            for _ in 0..2 {
                let Incoming::CapabilityRequest(call) = executor.receive().await? else {
                    return Err("expected capability request".to_owned());
                };
                executor
                    .send_capability_event(CapabilityEventV1::Started {
                        request_id: call.request_id.clone(),
                        run_id: call.run_id.clone(),
                        operation: call.operation,
                    })
                    .await?;
                let event = planner
                    .execute_capability_call(&call)
                    .map_err(|error| error.to_string())?;
                executor.send_capability_event(event).await?;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<(), String>(())
        });
        let event = host
            .execute_capability_call(
                &mut session,
                muxdock_share_proto::execution::CapabilityCallV1 {
                    protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                    request_id: "file-read".into(),
                    run_id: "file-run".into(),
                    capability_id: "workspace".into(),
                    operation: muxdock_share_proto::execution::ExecutionOperationV1::ReadFile,
                    args: muxdock_share_proto::execution::CapabilityCallArgsV1::ReadFile {
                        path_relative: "read.txt".into(),
                        max_bytes: 16,
                    },
                    timeout_ms: 5_000,
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            event,
            CapabilityEventV1::Finished {
                result,
                operation: muxdock_share_proto::execution::ExecutionOperationV1::ReadFile,
                ..
            } if *result == muxdock_share_proto::execution::CapabilityResultV1::ReadFile {
                bytes: b"hello".to_vec(),
                eof: true,
            }
        ));
        let event = match host
            .execute_capability_call(
                &mut session,
                muxdock_share_proto::execution::CapabilityCallV1 {
                    protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                    request_id: "file-write".into(),
                    run_id: "file-run".into(),
                    capability_id: "workspace".into(),
                    operation: muxdock_share_proto::execution::ExecutionOperationV1::WriteFile,
                    args: muxdock_share_proto::execution::CapabilityCallArgsV1::WriteFile {
                        path_relative: "written.txt".into(),
                        bytes: b"saved".to_vec(),
                        overwrite: false,
                    },
                    timeout_ms: 5_000,
                },
            )
            .await
        {
            Ok(event) => event,
            Err(error) => panic!(
                "write capability failed: {error}; executor={:?}",
                executor_task.await
            ),
        };
        assert!(matches!(
            event,
            CapabilityEventV1::Finished {
                result,
                operation: muxdock_share_proto::execution::ExecutionOperationV1::WriteFile,
                ..
            } if *result == muxdock_share_proto::execution::CapabilityResultV1::WriteFile {
                bytes_written: 5,
            }
        ));
        assert_eq!(
            std::fs::read(root.path().join("written.txt")).unwrap(),
            b"saved"
        );
        executor_task.await.unwrap().unwrap();
        host.close().await.unwrap();
    }

    #[test]
    fn mcp_cli_requires_an_explicit_broker_and_accepts_production_wss() {
        assert_eq!(parse_mcp_cli(&[]).unwrap(), None);
        let args = vec![
            MCP_ARG.into(),
            "--broker-url".into(),
            "wss://broker.example.test/ws".into(),
        ];
        let config = parse_mcp_cli(&args).unwrap().unwrap();
        assert_eq!(config.policy, BrokerUrlPolicy::Production);
        assert_eq!(config.broker.as_str(), "wss://broker.example.test/ws");
        assert!(parse_mcp_cli(&[MCP_ARG.into()]).is_err());

        let positional = vec![MCP_ARG.into(), "wss://broker.example.test/ws".into()];
        assert_eq!(parse_mcp_cli(&positional).unwrap(), Some(config));
    }

    #[test]
    fn mcp_cli_loopback_scope_is_explicit_and_validated() {
        let args = vec![
            MCP_ARG.into(),
            LOOPBACK_ARG.into(),
            BROKER_ARG.into(),
            "ws://127.0.0.1:8787/ws".into(),
        ];
        let config = parse_mcp_cli(&args).unwrap().unwrap();
        assert_eq!(config.policy, BrokerUrlPolicy::LoopbackDevelopment);
        assert!(
            parse_mcp_cli(&[
                MCP_ARG.into(),
                BROKER_ARG.into(),
                "ws://broker.example.test/ws".into(),
            ])
            .is_err()
        );
        assert!(
            parse_mcp_cli(&[
                MCP_ARG.into(),
                LOOPBACK_ARG.into(),
                BROKER_ARG.into(),
                "ws://127.0.0.1:8787/ws".into(),
                LOOPBACK_ARG.into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn mcp_cli_rejects_mixed_or_equals_style_arguments() {
        for args in [
            vec![OsString::from("--agent-bridge-mcp=bad")],
            vec![OsString::from("--agent-bridge-mcp-unknown")],
            vec![
                MCP_ARG.into(),
                "--broker-url=wss://broker.example.test/ws".into(),
            ],
            vec![MCP_ARG.into(), "--unknown".into()],
            vec!["--broker-url".into(), "wss://broker.example.test/ws".into()],
        ] {
            assert!(
                parse_mcp_cli(&args).is_err(),
                "unexpectedly accepted {args:?}"
            );
        }
    }
}
