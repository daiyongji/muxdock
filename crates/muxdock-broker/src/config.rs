use std::{
    error::Error as StdError,
    fmt, fs, io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

use muxdock_share_proto::{
    ATTACHMENT_CREDIT_MAX_CHUNKS, ATTACHMENT_MAX_BYTES, BOOTSTRAP_BUFFER_MAX_BYTES,
    BOOTSTRAP_BUFFER_MAX_FRAMES, SEALED_FRAME_MAX_BYTES,
};
use serde::Deserialize;
use url::{Host, Url};

const MAX_JOIN_TOKEN_TTL_SECONDS: u64 = 24 * 60 * 60;
const MAX_UNAUTHENTICATED_TIMEOUT_SECONDS: u64 = 60;
const MAX_WEBSOCKET_WRITE_TIMEOUT_SECONDS: u64 = 60;
const DEFAULT_ROOM_IDLE_TIMEOUT_SECONDS: u64 = 60 * 60;
const MAX_ROOM_IDLE_TIMEOUT_SECONDS: u64 = 24 * 60 * 60;
// A host that quits or restarts keeps its room for three days (ADR-0293).
const DEFAULT_HOST_RECONNECT_GRACE_SECONDS: u64 = 3 * 24 * 60 * 60;
const MAX_HOST_RECONNECT_GRACE_SECONDS: u64 = 7 * 24 * 60 * 60;
const DEFAULT_BOOTSTRAP_TIMEOUT_SECONDS: u64 = 15;
const MAX_BOOTSTRAP_TIMEOUT_SECONDS: u64 = 60;
const DEFAULT_ATTACHMENT_IDLE_TIMEOUT_SECONDS: u64 = 30;
const MAX_ATTACHMENT_IDLE_TIMEOUT_SECONDS: u64 = 5 * 60;
const DEFAULT_ATTACHMENT_CREDIT_CHUNKS: u32 = 8;
const MAX_CONNECTIONS: usize = 4096;
const MAX_ROOMS: usize = 1024;
const MAX_JOINERS_PER_ROOM: usize = 8;
const DEFAULT_CONNECTIONS_PER_SOURCE: usize = 32;
const DEFAULT_ROOMS_PER_SOURCE: usize = 8;
const MAX_CONTROL_QUEUE_FRAMES: usize = 1024;
const DEFAULT_DATA_QUEUE_FRAMES: usize = 512;
const MAX_BUFFERED_RELAY_BYTES_TOTAL: usize = 512 * 1024 * 1024;
const MAX_SOURCE_RATE_STATE_CAPACITY: usize = 65_536;
const MAX_SOURCE_RATE_STATE_TTL_SECONDS: u64 = 60 * 60;
const MAX_OPEN_RATE_PER_MINUTE: u32 = 120;
const MAX_OPEN_RATE_BURST: u32 = 30;
const MAX_JOIN_RATE_PER_MINUTE: u32 = 600;
const MAX_JOIN_RATE_BURST: u32 = 100;
const MAX_FAILED_JOIN_RATE_PER_MINUTE: u32 = 60;
const MAX_FAILED_JOIN_RATE_BURST: u32 = 20;

/// Complete broker deployment configuration.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrokerConfig {
    pub server: ServerConfig,
    pub limits: BrokerLimits,
}

impl BrokerConfig {
    /// Parse and validate one strict TOML configuration document.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for malformed TOML, unknown fields, invalid
    /// endpoint policy, or unsafe/zero limits.
    pub fn from_toml(input: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(input).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    /// Read and validate one configuration file.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for file I/O, parsing, or validation failures.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let input = fs::read_to_string(path).map_err(ConfigError::Io)?;
        Self::from_toml(&input)
    }

    /// Validate a programmatically constructed configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Invalid`] when an endpoint or limit is unsafe.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let public_endpoint_uses_tls = validate_public_ws_url(&self.server.public_ws_url)?;
        if !public_endpoint_uses_tls && !self.server.listen.ip().is_loopback() {
            return Err(ConfigError::Invalid(
                "a non-loopback listener requires a wss public_ws_url",
            ));
        }
        if self
            .server
            .state_path
            .as_deref()
            .is_some_and(|path| !path.is_absolute() || path.file_name().is_none())
        {
            return Err(ConfigError::Invalid(
                "state_path must be an absolute file path",
            ));
        }
        if self
            .server
            .metrics_listen
            .is_some_and(|address| !address.ip().is_loopback())
        {
            return Err(ConfigError::Invalid(
                "metrics_listen must use a loopback address",
            ));
        }
        self.limits.validate()
    }
}

/// Listener and advertised-endpoint configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub public_ws_url: String,
    pub metrics_listen: Option<SocketAddr>,
    pub trust_proxy_headers: bool,
    /// Where Live Share rooms are saved on graceful shutdown and read back on
    /// start, so hosts and viewers reconnect to the same rooms (ADR-0254).
    /// Without it a restart closes every room.
    pub state_path: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8787)),
            public_ws_url: "ws://127.0.0.1:8787/ws".to_owned(),
            metrics_listen: None,
            trust_proxy_headers: false,
            state_path: None,
        }
    }
}

/// Downward-configurable broker lifecycle and admission limits.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrokerLimits {
    pub max_connections: usize,
    pub max_rooms: usize,
    /// Open sockets one source (an IPv4 address or an IPv6 /64) may hold.
    /// Loopback sources are not capped (ADR-0253).
    pub max_connections_per_source: usize,
    /// Rooms one source may have opened, suspended rooms included.
    pub max_rooms_per_source: usize,
    pub max_joiners_per_room: usize,
    /// Legacy v4 setting accepted during deployment migration.
    ///
    /// Protocol v5 invites remain valid for the host room lifetime, so this
    /// value is intentionally not applied.
    pub join_token_ttl_seconds: Option<u64>,
    pub unauthenticated_timeout_seconds: u64,
    pub websocket_write_timeout_seconds: u64,
    pub room_idle_timeout_seconds: u64,
    pub host_reconnect_grace_seconds: u64,
    pub bootstrap_timeout_seconds: u64,
    pub attachment_idle_timeout_seconds: u64,
    pub attachment_max_bytes: u64,
    pub attachment_credit_chunks: u32,
    pub control_queue_frames: usize,
    pub data_queue_frames: usize,
    pub data_queue_bytes: usize,
    pub max_buffered_relay_bytes_total: usize,
    pub source_rate_state_capacity: usize,
    pub source_rate_state_ttl_seconds: u64,
    pub open_rate_per_minute: u32,
    pub open_rate_burst: u32,
    pub join_rate_per_minute: u32,
    pub join_rate_burst: u32,
    pub failed_join_rate_per_minute: u32,
    pub failed_join_rate_burst: u32,
}

impl BrokerLimits {
    #[must_use]
    pub const fn unauthenticated_timeout(&self) -> Duration {
        Duration::from_secs(self.unauthenticated_timeout_seconds)
    }

    #[must_use]
    pub const fn websocket_write_timeout(&self) -> Duration {
        Duration::from_secs(self.websocket_write_timeout_seconds)
    }

    #[must_use]
    pub const fn room_idle_timeout(&self) -> Duration {
        Duration::from_secs(self.room_idle_timeout_seconds)
    }

    #[must_use]
    pub const fn host_reconnect_grace(&self) -> Duration {
        Duration::from_secs(self.host_reconnect_grace_seconds)
    }

    #[must_use]
    pub const fn bootstrap_timeout(&self) -> Duration {
        Duration::from_secs(self.bootstrap_timeout_seconds)
    }

    #[must_use]
    pub const fn attachment_idle_timeout(&self) -> Duration {
        Duration::from_secs(self.attachment_idle_timeout_seconds)
    }

    #[must_use]
    pub const fn source_rate_state_ttl(&self) -> Duration {
        Duration::from_secs(self.source_rate_state_ttl_seconds)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        self.validate_capacity()?;
        self.validate_lifecycle()?;
        self.validate_queues()?;
        self.validate_source_limits()?;
        self.validate_rates()
    }

    fn validate_capacity(&self) -> Result<(), ConfigError> {
        if self.max_connections == 0 || self.max_connections > MAX_CONNECTIONS {
            return Err(ConfigError::Invalid(
                "max_connections must be between 1 and 4096",
            ));
        }
        if self.max_rooms == 0
            || self.max_rooms > MAX_ROOMS
            || self.max_rooms > self.max_connections
        {
            return Err(ConfigError::Invalid(
                "max_rooms must be between 1 and 1024 and no greater than max_connections",
            ));
        }
        // A per-source cap above the global one is allowed: it simply never
        // binds, so lowering a global cap does not require touching these.
        if self.max_connections_per_source == 0 || self.max_connections_per_source > MAX_CONNECTIONS
        {
            return Err(ConfigError::Invalid(
                "max_connections_per_source must be between 1 and 4096",
            ));
        }
        if self.max_rooms_per_source == 0 || self.max_rooms_per_source > MAX_ROOMS {
            return Err(ConfigError::Invalid(
                "max_rooms_per_source must be between 1 and 1024",
            ));
        }
        if self.max_joiners_per_room == 0
            || self.max_joiners_per_room > MAX_JOINERS_PER_ROOM
            || self.max_joiners_per_room >= self.max_connections
        {
            return Err(ConfigError::Invalid(
                "max_joiners_per_room must be between 1 and 8 and leave room for a host",
            ));
        }
        Ok(())
    }

    fn validate_lifecycle(&self) -> Result<(), ConfigError> {
        if let Some(ttl) = self.join_token_ttl_seconds
            && (ttl == 0 || ttl > MAX_JOIN_TOKEN_TTL_SECONDS)
        {
            return Err(ConfigError::Invalid(
                "legacy join_token_ttl_seconds must be between 1 and 86400",
            ));
        }
        if self.unauthenticated_timeout_seconds == 0
            || self.unauthenticated_timeout_seconds > MAX_UNAUTHENTICATED_TIMEOUT_SECONDS
        {
            return Err(ConfigError::Invalid(
                "unauthenticated_timeout_seconds must be between 1 and 60",
            ));
        }
        if self.websocket_write_timeout_seconds == 0
            || self.websocket_write_timeout_seconds > MAX_WEBSOCKET_WRITE_TIMEOUT_SECONDS
        {
            return Err(ConfigError::Invalid(
                "websocket_write_timeout_seconds must be between 1 and 60",
            ));
        }
        if self.room_idle_timeout_seconds == 0
            || self.room_idle_timeout_seconds > MAX_ROOM_IDLE_TIMEOUT_SECONDS
        {
            return Err(ConfigError::Invalid(
                "room_idle_timeout_seconds must be between 1 and 86400",
            ));
        }
        if self.host_reconnect_grace_seconds == 0
            || self.host_reconnect_grace_seconds > MAX_HOST_RECONNECT_GRACE_SECONDS
        {
            return Err(ConfigError::Invalid(
                "host_reconnect_grace_seconds must be between 1 and 604800",
            ));
        }
        if self.bootstrap_timeout_seconds == 0
            || self.bootstrap_timeout_seconds > MAX_BOOTSTRAP_TIMEOUT_SECONDS
        {
            return Err(ConfigError::Invalid(
                "bootstrap_timeout_seconds must be between 1 and 60",
            ));
        }
        if self.attachment_idle_timeout_seconds == 0
            || self.attachment_idle_timeout_seconds > MAX_ATTACHMENT_IDLE_TIMEOUT_SECONDS
        {
            return Err(ConfigError::Invalid(
                "attachment_idle_timeout_seconds must be between 1 and 300",
            ));
        }
        if self.room_idle_timeout_seconds < self.bootstrap_timeout_seconds {
            return Err(ConfigError::Invalid(
                "room_idle_timeout_seconds must not be shorter than bootstrap_timeout_seconds",
            ));
        }
        Ok(())
    }

    fn validate_queues(&self) -> Result<(), ConfigError> {
        if self.attachment_max_bytes == 0 || self.attachment_max_bytes > ATTACHMENT_MAX_BYTES {
            return Err(ConfigError::Invalid(
                "attachment_max_bytes must be between 1 and 104857600 (100 MiB)",
            ));
        }
        if self.attachment_credit_chunks == 0
            || self.attachment_credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS
        {
            return Err(ConfigError::Invalid(
                "attachment_credit_chunks must be between 1 and 64",
            ));
        }
        if self.control_queue_frames < 2 || self.control_queue_frames > MAX_CONTROL_QUEUE_FRAMES {
            return Err(ConfigError::Invalid(
                "control_queue_frames must be between 2 and 1024",
            ));
        }
        if self.data_queue_frames == 0 || self.data_queue_frames > BOOTSTRAP_BUFFER_MAX_FRAMES {
            return Err(ConfigError::Invalid(
                "data_queue_frames must be between 1 and 4096",
            ));
        }
        if self.data_queue_bytes < SEALED_FRAME_MAX_BYTES
            || self.data_queue_bytes > BOOTSTRAP_BUFFER_MAX_BYTES
        {
            return Err(ConfigError::Invalid(
                "data_queue_bytes must be between 524288 and 4194304",
            ));
        }
        if self.max_buffered_relay_bytes_total < self.data_queue_bytes
            || self.max_buffered_relay_bytes_total > MAX_BUFFERED_RELAY_BYTES_TOTAL
        {
            return Err(ConfigError::Invalid(
                "max_buffered_relay_bytes_total must fit one data queue and not exceed 536870912",
            ));
        }
        Ok(())
    }

    fn validate_source_limits(&self) -> Result<(), ConfigError> {
        if self.source_rate_state_capacity == 0
            || self.source_rate_state_capacity > MAX_SOURCE_RATE_STATE_CAPACITY
        {
            return Err(ConfigError::Invalid(
                "source_rate_state_capacity must be between 1 and 65536",
            ));
        }
        if self.source_rate_state_ttl_seconds == 0
            || self.source_rate_state_ttl_seconds > MAX_SOURCE_RATE_STATE_TTL_SECONDS
        {
            return Err(ConfigError::Invalid(
                "source_rate_state_ttl_seconds must be between 1 and 3600",
            ));
        }
        Ok(())
    }

    fn validate_rates(&self) -> Result<(), ConfigError> {
        validate_rate(
            self.open_rate_per_minute,
            self.open_rate_burst,
            MAX_OPEN_RATE_PER_MINUTE,
            MAX_OPEN_RATE_BURST,
            "open",
        )?;
        validate_rate(
            self.join_rate_per_minute,
            self.join_rate_burst,
            MAX_JOIN_RATE_PER_MINUTE,
            MAX_JOIN_RATE_BURST,
            "join",
        )?;
        validate_rate(
            self.failed_join_rate_per_minute,
            self.failed_join_rate_burst,
            MAX_FAILED_JOIN_RATE_PER_MINUTE,
            MAX_FAILED_JOIN_RATE_BURST,
            "failed_join",
        )?;
        Ok(())
    }
}

impl Default for BrokerLimits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            max_rooms: MAX_ROOMS,
            max_connections_per_source: DEFAULT_CONNECTIONS_PER_SOURCE,
            max_rooms_per_source: DEFAULT_ROOMS_PER_SOURCE,
            max_joiners_per_room: MAX_JOINERS_PER_ROOM,
            join_token_ttl_seconds: None,
            unauthenticated_timeout_seconds: 10,
            websocket_write_timeout_seconds: 10,
            room_idle_timeout_seconds: DEFAULT_ROOM_IDLE_TIMEOUT_SECONDS,
            host_reconnect_grace_seconds: DEFAULT_HOST_RECONNECT_GRACE_SECONDS,
            bootstrap_timeout_seconds: DEFAULT_BOOTSTRAP_TIMEOUT_SECONDS,
            attachment_idle_timeout_seconds: DEFAULT_ATTACHMENT_IDLE_TIMEOUT_SECONDS,
            attachment_max_bytes: ATTACHMENT_MAX_BYTES,
            attachment_credit_chunks: DEFAULT_ATTACHMENT_CREDIT_CHUNKS,
            control_queue_frames: 64,
            data_queue_frames: DEFAULT_DATA_QUEUE_FRAMES,
            data_queue_bytes: BOOTSTRAP_BUFFER_MAX_BYTES,
            max_buffered_relay_bytes_total: MAX_BUFFERED_RELAY_BYTES_TOTAL,
            source_rate_state_capacity: 16_384,
            source_rate_state_ttl_seconds: 10 * 60,
            open_rate_per_minute: 30,
            open_rate_burst: 10,
            join_rate_per_minute: 120,
            join_rate_burst: 30,
            failed_join_rate_per_minute: 20,
            failed_join_rate_burst: 5,
        }
    }
}

fn validate_rate(
    per_minute: u32,
    burst: u32,
    max_per_minute: u32,
    max_burst: u32,
    label: &'static str,
) -> Result<(), ConfigError> {
    if per_minute == 0 || per_minute > max_per_minute || burst == 0 || burst > max_burst {
        return Err(ConfigError::Invalid(match label {
            "open" => "open rate exceeds its hard cap or is zero",
            "join" => "join rate exceeds its hard cap or is zero",
            "failed_join" => "failed join rate exceeds its hard cap or is zero",
            _ => "rate exceeds its hard cap or is zero",
        }));
    }
    if burst > per_minute {
        return Err(ConfigError::Invalid(
            "rate burst must not exceed its per-minute rate",
        ));
    }
    Ok(())
}

fn validate_public_ws_url(value: &str) -> Result<bool, ConfigError> {
    let url = Url::parse(value)
        .map_err(|_| ConfigError::Invalid("public_ws_url must be an absolute URL"))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(ConfigError::Invalid(
            "public_ws_url must not contain userinfo or a fragment",
        ));
    }
    if url.path() != "/ws" || url.query().is_some() {
        return Err(ConfigError::Invalid(
            "public_ws_url must use the exact /ws path without a query",
        ));
    }
    match (url.scheme(), url.host()) {
        ("wss", Some(_)) => Ok(true),
        ("ws", Some(host)) if is_loopback_host(&host) => Ok(false),
        _ => Err(ConfigError::Invalid(
            "public_ws_url must use wss, except ws is allowed for loopback development",
        )),
    }
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(address) => IpAddr::V4(*address).is_loopback(),
        Host::Ipv6(address) => IpAddr::V6(*address).is_loopback(),
    }
}

/// Broker configuration failure with no secret-bearing source text in Display.
#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Parse(toml::de::Error),
    Invalid(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => f.write_str("failed to read broker configuration"),
            Self::Parse(_) => f.write_str("broker configuration is not valid TOML"),
            Self::Invalid(reason) => write!(f, "invalid broker configuration: {reason}"),
        }
    }
}

impl StdError for ConfigError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn defaults_are_loopback_and_bounded() {
        let config = BrokerConfig::default();
        config.validate().unwrap();
        assert!(config.server.listen.ip().is_loopback());
        assert_eq!(config.server.public_ws_url, "ws://127.0.0.1:8787/ws");
        assert_eq!(config.limits.max_joiners_per_room, 8);
        assert_eq!(config.limits.max_connections_per_source, 32);
        assert_eq!(config.limits.max_rooms_per_source, 8);
        assert_eq!(config.limits.join_token_ttl_seconds, None);
        assert_eq!(
            config.limits.host_reconnect_grace(),
            Duration::from_hours(72)
        );
        assert_eq!(config.limits.data_queue_frames, DEFAULT_DATA_QUEUE_FRAMES);
        assert_eq!(config.limits.data_queue_bytes, BOOTSTRAP_BUFFER_MAX_BYTES);
        assert_eq!(
            config.limits.max_buffered_relay_bytes_total,
            MAX_BUFFERED_RELAY_BYTES_TOTAL
        );
        assert_eq!(
            config.limits.bootstrap_timeout(),
            Duration::from_secs(DEFAULT_BOOTSTRAP_TIMEOUT_SECONDS)
        );
        assert_eq!(
            config.limits.attachment_idle_timeout(),
            Duration::from_secs(DEFAULT_ATTACHMENT_IDLE_TIMEOUT_SECONDS)
        );
        assert_eq!(
            config.limits.attachment_credit_chunks,
            DEFAULT_ATTACHMENT_CREDIT_CHUNKS
        );
    }

    #[test]
    fn config_parses_strict_server_and_limits() {
        let config = BrokerConfig::from_toml(
            r#"
                [server]
                listen = "0.0.0.0:9000"
                public_ws_url = "wss://broker.example.com/ws"
                trust_proxy_headers = false

                [limits]
                max_connections = 100
                max_rooms = 20
                max_connections_per_source = 10
                max_rooms_per_source = 3
                max_joiners_per_room = 4
                join_token_ttl_seconds = 900
                unauthenticated_timeout_seconds = 5
                websocket_write_timeout_seconds = 7
                room_idle_timeout_seconds = 600
                host_reconnect_grace_seconds = 1200
                bootstrap_timeout_seconds = 10
                attachment_idle_timeout_seconds = 20
                attachment_max_bytes = 10485760
                attachment_credit_chunks = 4
                control_queue_frames = 32
                data_queue_frames = 256
                data_queue_bytes = 2097152
                max_buffered_relay_bytes_total = 67108864
                source_rate_state_capacity = 1000
                source_rate_state_ttl_seconds = 300
                open_rate_per_minute = 20
                open_rate_burst = 5
                join_rate_per_minute = 60
                join_rate_burst = 10
                failed_join_rate_per_minute = 10
                failed_join_rate_burst = 3
            "#,
        )
        .unwrap();
        assert_eq!(config.server.listen.port(), 9000);
        assert_eq!(config.limits.max_rooms, 20);
        assert_eq!(config.limits.max_connections_per_source, 10);
        assert_eq!(config.limits.max_rooms_per_source, 3);
        assert_eq!(config.limits.join_token_ttl_seconds, Some(900));
        assert_eq!(
            config.limits.host_reconnect_grace(),
            Duration::from_mins(20)
        );
        assert_eq!(
            config.limits.websocket_write_timeout(),
            Duration::from_secs(7)
        );
        assert_eq!(config.limits.data_queue_frames, 256);
        assert_eq!(config.limits.attachment_max_bytes, 10 * 1024 * 1024);
        assert_eq!(config.limits.attachment_credit_chunks, 4);
        assert_eq!(config.limits.data_queue_bytes, 2 * 1024 * 1024);
        assert_eq!(
            config.limits.max_buffered_relay_bytes_total,
            64 * 1024 * 1024
        );
        assert_eq!(config.limits.source_rate_state_capacity, 1000);
        assert_eq!(config.limits.failed_join_rate_burst, 3);
    }

    #[test]
    fn attachment_limit_defaults_to_100_mib_and_accepts_lower_deployment_caps() {
        assert_eq!(
            BrokerConfig::default().limits.attachment_max_bytes,
            100 * 1024 * 1024
        );
        for limit in [20 * 1024 * 1024, 34_638 * 1024, 100 * 1024 * 1024] {
            let config =
                BrokerConfig::from_toml(&format!("[limits]\nattachment_max_bytes = {limit}"))
                    .unwrap();
            assert_eq!(config.limits.attachment_max_bytes, limit);
        }
    }

    #[test]
    fn config_rejects_unknown_fields_and_unsafe_public_ws() {
        assert!(BrokerConfig::from_toml("[server]\nunknown = true").is_err());
        assert!(
            BrokerConfig::from_toml("[server]\npublic_ws_url = \"ws://broker.example.com/ws\"")
                .is_err()
        );
        assert!(
            BrokerConfig::from_toml(
                "[server]\npublic_ws_url = \"wss://user@broker.example.com/ws\""
            )
            .is_err()
        );
        assert!(BrokerConfig::from_toml("[server]\nlisten = \"0.0.0.0:8787\"").is_err());
        assert!(BrokerConfig::from_toml("[server]\nmetrics_listen = \"0.0.0.0:9090\"").is_err());
    }

    #[test]
    fn state_path_must_be_an_absolute_file() {
        assert!(BrokerConfig::from_toml("[server]\nstate_path = \"rooms.json\"").is_err());
        let absolute = std::env::temp_dir().join("muxdock-rooms.json");
        let config = BrokerConfig::from_toml(&format!(
            "[server]\nstate_path = {:?}",
            absolute.to_string_lossy()
        ))
        .unwrap();
        assert_eq!(config.server.state_path, Some(absolute));
        assert_eq!(BrokerConfig::default().server.state_path, None);
    }

    #[test]
    fn config_rejects_zero_or_unbounded_limits() {
        assert!(BrokerConfig::from_toml("[limits]\nmax_connections = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_connections = 4097").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_rooms = 1025").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_joiners_per_room = 9").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_connections_per_source = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_connections_per_source = 4097").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_rooms_per_source = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nmax_rooms_per_source = 1025").is_err());
        // A per-source cap above a lowered global cap is accepted.
        assert!(BrokerConfig::from_toml("[limits]\nmax_rooms = 4\nmax_connections = 16").is_ok());
        assert!(BrokerConfig::from_toml("[limits]\njoin_token_ttl_seconds = 999999").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nwebsocket_write_timeout_seconds = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nhost_reconnect_grace_seconds = 0").is_err());
        assert!(
            BrokerConfig::from_toml("[limits]\nhost_reconnect_grace_seconds = 604801").is_err()
        );
        assert!(
            BrokerConfig::from_toml(
                "[limits]
host_reconnect_grace_seconds = 604800"
            )
            .is_ok()
        );
        assert!(
            BrokerConfig::from_toml("[limits]\nwebsocket_write_timeout_seconds = 999999").is_err()
        );
        assert!(BrokerConfig::from_toml("[limits]\ncontrol_queue_frames = 1").is_err());
        assert!(BrokerConfig::from_toml("[limits]\ncontrol_queue_frames = 999999").is_err());
        assert!(BrokerConfig::from_toml("[limits]\ndata_queue_frames = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\ndata_queue_frames = 999999").is_err());
        assert!(BrokerConfig::from_toml("[limits]\ndata_queue_bytes = 1024").is_err());
        assert!(BrokerConfig::from_toml("[limits]\ndata_queue_bytes = 999999999").is_err());
        assert!(
            BrokerConfig::from_toml(
                "[limits]\nroom_idle_timeout_seconds = 5\nbootstrap_timeout_seconds = 10"
            )
            .is_err()
        );
        assert!(BrokerConfig::from_toml("[limits]\nbootstrap_timeout_seconds = 61").is_err());
        assert!(
            BrokerConfig::from_toml("[limits]\nattachment_idle_timeout_seconds = 301").is_err()
        );
        assert!(BrokerConfig::from_toml("[limits]\nattachment_max_bytes = 0").is_err());
        assert!(
            BrokerConfig::from_toml(&format!(
                "[limits]\nattachment_max_bytes = {}",
                ATTACHMENT_MAX_BYTES + 1
            ))
            .is_err()
        );
        assert!(BrokerConfig::from_toml("[limits]\nattachment_credit_chunks = 65").is_err());
        assert!(
            BrokerConfig::from_toml("[limits]\nmax_buffered_relay_bytes_total = 1024").is_err()
        );
        assert!(
            BrokerConfig::from_toml("[limits]\nmax_buffered_relay_bytes_total = 999999999")
                .is_err()
        );
        assert!(BrokerConfig::from_toml("[limits]\nsource_rate_state_capacity = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nsource_rate_state_capacity = 999999").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nsource_rate_state_ttl_seconds = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\nopen_rate_per_minute = 0").is_err());
        assert!(BrokerConfig::from_toml("[limits]\njoin_rate_per_minute = 999999").is_err());
        assert!(
            BrokerConfig::from_toml(
                "[limits]\nfailed_join_rate_per_minute = 5\nfailed_join_rate_burst = 6"
            )
            .is_err()
        );
    }
}
