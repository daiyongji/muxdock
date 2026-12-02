//! Explicit file storage for one Manager ledger (ADR-0117).
//!
//! Only cooperating writers using this sidecar lock are serialized. Callers must
//! use one stable path in a trusted, user-owned directory. Transactions accept
//! typed ledger decisions; deliver external actions only after persistence and
//! delivery-state reconciliation. Atomic replacement and file syncing do not promise
//! parent-directory durability after power loss. No global data path is selected.

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use muxdock_core::manager::{DecisionReceipt, DecisionRequest, LedgerError, ManagerLedger};
use muxdock_core::manager_workspace::WorkspaceError;
use serde::{Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

/// Bound the initial journal format until compaction has a separate design.
pub const MAX_LEDGER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum ManagerStoreError {
    InvalidPath,
    Busy,
    TooLarge,
    Format(String),
    Ledger(LedgerError),
    Workspace(WorkspaceError),
    Io(io::Error),
}

impl fmt::Display for ManagerStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => f.write_str("Manager storage requires an absolute path"),
            Self::Busy => f.write_str("another writer holds the Manager storage lock"),
            Self::TooLarge => write!(f, "Manager record exceeds {MAX_LEDGER_BYTES} bytes"),
            Self::Format(reason) => write!(f, "invalid Manager record: {reason}"),
            Self::Ledger(error) => error.fmt(f),
            Self::Workspace(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ManagerStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Ledger(error) => Some(error),
            Self::Workspace(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ManagerStoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<WorkspaceError> for ManagerStoreError {
    fn from(error: WorkspaceError) -> Self {
        Self::Workspace(error)
    }
}

/// No filesystem access occurs until load or transact.
#[derive(Debug, Clone)]
pub struct FileManagerLedger {
    path: PathBuf,
}

impl FileManagerLedger {
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn parent(&self) -> Result<&Path, ManagerStoreError> {
        if !self.path.is_absolute() || self.path.file_name().is_none() {
            return Err(ManagerStoreError::InvalidPath);
        }
        self.path.parent().ok_or(ManagerStoreError::InvalidPath)
    }

    /// Reads an atomic old-or-new snapshot without creating directories or locks.
    /// Only a missing file is empty; corrupt or incompatible data is an error.
    pub fn load(&self) -> Result<ManagerLedger, ManagerStoreError> {
        self.parent()?;
        read_ledger(&self.path)
    }

    /// Return a decision receipt only after its snapshot is synced and replaced.
    /// Replayed decisions retain their original receipt; callers must still
    /// reconcile current Run delivery before sending any recorded action.
    pub fn transact(&self, request: DecisionRequest) -> Result<DecisionReceipt, ManagerStoreError> {
        self.edit(|ledger| ledger.transact(request))
    }

    fn edit<T>(
        &self,
        change: impl FnOnce(&mut ManagerLedger) -> Result<T, LedgerError>,
    ) -> Result<T, ManagerStoreError> {
        let parent = self.parent()?;
        fs::create_dir_all(parent)?;
        // Resolve parent aliases once; the final file and lock must not be links.
        let path = fs::canonicalize(parent)?.join(
            self.path
                .file_name()
                .ok_or(ManagerStoreError::InvalidPath)?,
        );
        let lock = acquire_lock(&path)?;
        let before = read_ledger(&path)?;
        let mut next = before.clone();
        let result = change(&mut next).map_err(ManagerStoreError::Ledger)?;
        if !next.history().starts_with(before.history()) {
            return Err(ManagerStoreError::Ledger(LedgerError::Invalid(
                "transaction rewrote committed ledger history",
            )));
        }
        next.validate().map_err(ManagerStoreError::Ledger)?;
        if next != before {
            write_document(&path, &next, false)?;
        }
        drop(lock);
        Ok(result)
    }
}

fn reject_non_file(path: &Path) -> Result<(), ManagerStoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => Err(ManagerStoreError::Format(
            "ledger and lock entries must be regular files, not links or directories".into(),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

pub(crate) fn acquire_lock(path: &Path) -> Result<File, ManagerStoreError> {
    let path = lock_path(path);
    reject_non_file(&path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(ManagerStoreError::Busy),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn read_ledger(path: &Path) -> Result<ManagerLedger, ManagerStoreError> {
    match read_document(path) {
        Err(ManagerStoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            Ok(ManagerLedger::default())
        }
        result => result,
    }
}

/// Strict reads for registered Managers: missing never means an empty ledger.
pub(crate) fn read_document<T: DeserializeOwned>(path: &Path) -> Result<T, ManagerStoreError> {
    reject_non_file(path)?;
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ManagerStoreError::Format(
            "ledger is not a regular file".into(),
        ));
    }
    if file.metadata()?.len() > MAX_LEDGER_BYTES as u64 {
        return Err(ManagerStoreError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take((MAX_LEDGER_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LEDGER_BYTES {
        return Err(ManagerStoreError::TooLarge);
    }
    serde_json::from_slice(&bytes).map_err(|error| ManagerStoreError::Format(error.to_string()))
}

struct BoundedBytes {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}
impl Write for BoundedBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("ledger serialization limit"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_document(value: &impl Serialize) -> Result<Vec<u8>, ManagerStoreError> {
    let mut output = BoundedBytes {
        bytes: Vec::new(),
        limit: MAX_LEDGER_BYTES,
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut output, value) {
        return Err(if output.exceeded {
            ManagerStoreError::TooLarge
        } else {
            ManagerStoreError::Format(error.to_string())
        });
    }
    output
        .write_all(b"\n")
        .map_err(|_| ManagerStoreError::TooLarge)?;
    Ok(output.bytes)
}

/// Caller holds the stable sidecar lock. Creation never overwrites an entry.
pub(crate) fn write_document(
    path: &Path,
    value: &impl Serialize,
    create_new: bool,
) -> Result<(), ManagerStoreError> {
    reject_non_file(path)?;
    let bytes = encode_document(value)?;
    let mut temporary =
        NamedTempFile::new_in(path.parent().ok_or(ManagerStoreError::InvalidPath)?)?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    if create_new {
        temporary.persist_noclobber(path)
    } else {
        temporary.persist(path)
    }
    .map_err(|error| ManagerStoreError::Io(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::manager::{Change, DecisionRequest, EventId, GoalId, OperationId};

    fn decision(event: &str, operation: &str, revision: u64, goal: &str) -> DecisionRequest {
        DecisionRequest {
            source_event: EventId(event.into()),
            operation_id: OperationId(operation.into()),
            expected_revision: revision,
            rationale: "store fixture".into(),
            changes: vec![Change::CreateGoal {
                id: GoalId(goal.into()),
                objective: "fixture goal".into(),
                acceptance: "fixture acceptance".into(),
            }],
        }
    }

    #[test]
    fn snapshot_reopens_and_event_replay_preserves_the_original_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let first = FileManagerLedger::at(&path);
        assert_eq!(first.load()?.revision(), 0);
        assert!(!lock_path(&path).exists());
        let receipt = first.transact(decision("event", "op", 0, "goal"))?;
        let original = fs::read(&path)?;
        let sentinel = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_234_567_890);
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(sentinel)?;
        let original_modified = fs::metadata(&path)?.modified()?;
        let restored = FileManagerLedger::at(&path);
        assert_eq!(restored.load()?.revision(), 1);
        let replay = restored.transact(decision("event", "changed", 0, "extra"))?;
        assert_eq!(receipt, replay);
        assert_eq!(fs::metadata(&path)?.modified()?, original_modified);
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(restored.load()?.goals().len(), 1);
        let stale = restored.transact(decision("other", "op2", 0, "extra"));
        assert!(matches!(
            stale,
            Err(ManagerStoreError::Ledger(LedgerError::StaleRevision { .. }))
        ));
        assert_eq!(fs::read(&path)?, original);
        Ok(())
    }

    #[test]
    fn corrupt_unknown_or_oversized_data_is_never_replaced()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let store = FileManagerLedger::at(&path);
        for bytes in [b"{broken".as_slice(), br#"{"version":999,"decisions":[]}"#] {
            fs::write(&path, bytes)?;
            assert!(store.load().is_err());
            assert!(store.transact(decision("e", "o", 0, "g")).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        let file = File::create(&path)?;
        file.set_len((MAX_LEDGER_BYTES + 1) as u64)?;
        drop(file);
        assert!(matches!(store.load(), Err(ManagerStoreError::TooLarge)));
        assert!(matches!(
            store.edit(|_| Ok(())),
            Err(ManagerStoreError::TooLarge)
        ));
        assert_eq!(fs::metadata(&path)?.len(), (MAX_LEDGER_BYTES + 1) as u64);
        Ok(())
    }

    #[test]
    fn rejected_closure_never_persists_intermediate_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let store = FileManagerLedger::at(&path);
        store.transact(decision("e1", "o1", 0, "g1"))?;
        let original = fs::read(&path)?;
        let rejected: Result<(), ManagerStoreError> = store.edit(|ledger| {
            ledger.transact(decision("e2", "o2", 1, "g2"))?;
            Err(LedgerError::Invalid("fixture rejection"))
        });
        assert!(matches!(rejected, Err(ManagerStoreError::Ledger(_))));
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(store.load()?.goals().len(), 1);
        Ok(())
    }

    #[test]
    fn replacing_history_with_an_equally_valid_fork_is_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let store = FileManagerLedger::at(&path);
        store.transact(decision("e1", "o1", 0, "g1"))?;
        let original = fs::read(&path)?;
        let rejected = store.edit(|ledger| {
            let mut fork = ManagerLedger::default();
            fork.transact(decision("other", "other", 0, "other"))?;
            *ledger = fork;
            Ok(())
        });
        assert!(matches!(rejected, Err(ManagerStoreError::Ledger(_))));
        assert_eq!(fs::read(&path)?, original);
        Ok(())
    }

    #[test]
    fn competing_store_fails_without_waiting_and_lock_survives_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let held = acquire_lock(&path)?;
        let other = FileManagerLedger::at(&path);
        assert!(matches!(
            other.edit(|_| Ok(())),
            Err(ManagerStoreError::Busy)
        ));
        assert!(!path.exists());
        drop(held);
        other.transact(decision("e1", "o1", 0, "g1"))?;
        other.edit(|ledger| {
            assert!(matches!(
                FileManagerLedger::at(&path).edit(|_| Ok(())),
                Err(ManagerStoreError::Busy)
            ));
            ledger.transact(decision("e2", "o2", 1, "g2"))
        })?;
        assert_eq!(other.load()?.revision(), 2);
        Ok(())
    }

    #[test]
    fn invalid_paths_directories_and_lock_entries_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(matches!(
            FileManagerLedger::at("relative.json").load(),
            Err(ManagerStoreError::InvalidPath)
        ));
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        fs::create_dir(&path)?;
        assert!(FileManagerLedger::at(&path).load().is_err());
        let other = dir.path().join("other.json");
        fs::create_dir(lock_path(&other))?;
        assert!(FileManagerLedger::at(&other).edit(|_| Ok(())).is_err());
        assert!(!other.exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn replacement_failure_preserves_the_old_snapshot_and_returns_no_receipt()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ledger.json");
        let store = FileManagerLedger::at(&path);
        store.transact(decision("e1", "o1", 0, "g1"))?;
        let before = fs::read(&path)?;
        let original_permissions = fs::metadata(&path)?.permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly)?;
        let outcome = store.transact(decision("e2", "o2", 1, "g2"));
        // Restore the exact original attributes before assertions/tempdir cleanup.
        fs::set_permissions(&path, original_permissions)?;
        assert!(matches!(outcome, Err(ManagerStoreError::Io(_))));
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(store.load()?.revision(), 1);
        Ok(())
    }
    #[test]
    fn serialized_output_is_bounded_before_allocation_grows() {
        let mut output = BoundedBytes {
            bytes: Vec::new(),
            limit: 8,
            exceeded: false,
        };
        assert!(output.write_all(b"12345678").is_ok());
        assert!(output.write_all(b"9").is_err());
        assert_eq!(output.bytes.len(), 8);
        assert!(output.exceeded);
    }
}

#[cfg(test)]
#[path = "manager_message_store_tests.rs"]
mod message_tests;
