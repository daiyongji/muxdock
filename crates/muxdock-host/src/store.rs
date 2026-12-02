//! Durable project ownership and launch journal. Never logs capabilities.

use muxdock_platform::host_service::{ensure_private_dir, write_private_atomic};
use muxdock_project_proto::{
    api::{ApiResult, InviteDto, ParticipantDto, ProjectDto, SessionDto},
    crypto::{KeyPair, random_secret},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

const STATE_MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct ParticipantRecord {
    pub dto: ParticipantDto,
    pub public_key: String,
    pub secret_digest: String,
    pub invite_id: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct InviteRecord {
    pub dto: InviteDto,
    pub secret_digest: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub dto: SessionDto,
    pub ipc_secret: String,
    pub runner_instance: Option<String>,
    pub boot_id: Option<String>,
    pub stop_requested: bool,
    pub start_requested: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Operation {
    pub actor: String,
    pub fingerprint: String,
    pub result: ApiResult,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Audit {
    pub at_ms: u64,
    pub actor: String,
    pub action: String,
    pub object: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostState {
    pub version: u32,
    pub host_secret: Vec<u8>,
    pub admin_digest: String,
    pub generation: u64,
    pub draining: bool,
    pub projects: BTreeMap<String, ProjectDto>,
    pub participants: BTreeMap<String, ParticipantRecord>,
    pub invites: BTreeMap<String, InviteRecord>,
    pub sessions: BTreeMap<String, SessionRecord>,
    pub operations: BTreeMap<String, Operation>,
    pub audit: Vec<Audit>,
}

pub struct Store {
    pub state: HostState,
    directory: PathBuf,
    _lock: fs::File,
}

impl Store {
    /// Initialize fresh owner-only state; refuses to overwrite an existing Host.
    /// # Errors
    /// Returns filesystem/random errors and existing-state conflicts.
    pub fn initialize(directory: &Path) -> io::Result<(String, String)> {
        ensure_private_dir(directory)?;
        let lock = open_lock(directory)?;
        if directory.join("state.json").exists() {
            return Err(io::Error::other("Host already initialized"));
        }
        let key = KeyPair::generate().map_err(io::Error::other)?;
        let admin = random_secret().map_err(io::Error::other)?;
        let state = HostState {
            version: 1,
            host_secret: key.secret_bytes().to_vec(),
            admin_digest: digest(&admin),
            generation: 0,
            draining: false,
            projects: BTreeMap::new(),
            participants: BTreeMap::new(),
            invites: BTreeMap::new(),
            sessions: BTreeMap::new(),
            operations: BTreeMap::new(),
            audit: Vec::new(),
        };
        let store = Self {
            state,
            directory: directory.to_owned(),
            _lock: lock,
        };
        store.save()?;
        Ok((key.public_key_hex(), admin))
    }

    /// Exclusively open an initialized Host and fence its previous process.
    /// # Errors
    /// Rejects absent/corrupt state and another running controller.
    pub fn open(directory: &Path) -> io::Result<Self> {
        ensure_private_dir(directory)?;
        let lock = open_lock(directory)?;
        let bytes = read_bounded(&directory.join("state.json"), STATE_MAX_BYTES)?;
        let mut state: HostState = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if state.version != 1 {
            return Err(io::Error::other("unsupported Host state version"));
        }
        KeyPair::from_secret_bytes(&state.host_secret).map_err(io::Error::other)?;
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Host generation exhausted"))?;
        let store = Self {
            state,
            directory: directory.to_owned(),
            _lock: lock,
        };
        store.save()?;
        Ok(store)
    }

    /// Commit state before acknowledging externally observable mutations.
    /// # Errors
    /// Fails if state cannot be encoded or atomically persisted.
    pub fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.state).map_err(io::Error::other)?;
        if bytes.len() as u64 > STATE_MAX_BYTES {
            return Err(io::Error::other("Host state capacity reached"));
        }
        write_private_atomic(&self.directory.join("state.json"), &bytes)
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn audit(&mut self, actor: &str, action: &str, object: &str) {
        self.state.audit.push(Audit {
            at_ms: now_ms(),
            actor: actor.into(),
            action: action.into(),
            object: object.into(),
        });
        if self.state.audit.len() > 2048 {
            self.state.audit.drain(..self.state.audit.len() - 2048);
        }
    }
}

fn open_lock(directory: &Path) -> io::Result<fs::File> {
    let path = directory.join("controller.lock");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()
        .map_err(|_| io::Error::other("another Host controller holds this state directory"))?;
    Ok(file)
}

pub(crate) fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::other("state file exceeds size limit"));
    }
    Ok(bytes)
}

#[must_use]
pub fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[must_use]
pub fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[must_use]
pub fn matches_secret(secret: &str, expected_digest: &str) -> bool {
    secret.len() == 64
        && digest(secret)
            .as_bytes()
            .ct_eq(expected_digest.as_bytes())
            .into()
}

/// Generate an opaque filesystem-safe object ID.
/// # Errors
/// Fails if operating-system randomness is unavailable.
pub fn new_id() -> io::Result<String> {
    random_secret()
        .map(|value| value[..32].to_owned())
        .map_err(io::Error::other)
}
