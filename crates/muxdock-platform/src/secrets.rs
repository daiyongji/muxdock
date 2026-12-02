//! Credential storage abstraction backed by the [`keyring`] crate.
//!
//! [`keyring`]: https://crates.io/crates/keyring
//!
//! Per ADR-0006: Win Credential Manager via `CredReadW`/`CredWriteW`,
//! macOS Keychain via Security Services, Linux secret-service. The
//! `keyring` crate handles the platform dispatch internally.
//!
//! # Conventions
//!
//! - Service name is always `"muxdock"` (passed to keyring's `service`
//!   field). Account is the caller-supplied `key`.
//! - Set with empty value deletes (matches the C++ behaviour where an
//!   empty string in `CredentialBlob` was treated as "remove").
//! - Errors don't distinguish between "not found" and "actually empty"
//!   on the read path — both surface as `Ok(None)`. This matches what
//!   callers actually want.
//!
//! # Why a trait
//!
//! Tests want an in-memory implementation; the bin crate wants the real
//! one; future Windows-CI matrix runs without a real Credential Manager
//! want a no-op. The trait gives us all three.

use std::collections::HashMap;
use std::sync::Mutex;

const SERVICE: &str = "muxdock";

/// Errors from `SecretStore` operations. Wrap `keyring::Error` so callers
/// don't transitively depend on it.
#[derive(Debug)]
pub enum SecretError {
    /// The platform credential store rejected the operation.
    Backend(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Backend(s) => write!(f, "secret store backend error: {s}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// Persistence interface for short string secrets (API tokens, SSH
/// passphrases, etc.). Per ADR-0006, muxdock stores all secrets through
/// this trait; nothing goes to plain config files.
pub trait SecretStore: Send + Sync {
    /// Read the secret for `key`. Returns `Ok(None)` for "no entry"
    /// (vs `Err` for backend failures — distinguish so callers can
    /// retry on transient errors but treat absence as user-actionable).
    fn get(&self, key: &str) -> Result<Option<String>, SecretError>;

    /// Store `value` under `key`. Empty `value` deletes the entry.
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError>;

    /// Delete the entry for `key`. No-op when nothing was stored.
    fn delete(&self, key: &str) -> Result<(), SecretError>;
}

/// Real-system implementation. Each call constructs a fresh
/// `keyring::Entry` — they're cheap and the connection-pool semantics
/// don't matter for our access pattern (a few reads at startup, set on
/// "save credential" UI action).
#[derive(Debug, Default)]
pub struct KeyringSecretStore;

impl KeyringSecretStore {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    fn entry(key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, key).map_err(|e| SecretError::Backend(e.to_string()))
    }
}

impl SecretStore for KeyringSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        let entry = Self::entry(key)?;
        match entry.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Backend(e.to_string())),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        let entry = Self::entry(key)?;
        if value.is_empty() {
            return self.delete(key);
        }
        entry
            .set_password(value)
            .map_err(|e| SecretError::Backend(e.to_string()))
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        let entry = Self::entry(key)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Backend(e.to_string())),
        }
    }
}

/// In-memory implementation, intended for tests and headless tools.
/// Thread-safe via a single `Mutex`; this is fine for the access
/// pattern (one process, low frequency).
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl InMemorySecretStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored entries.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned (a previous panicking
    /// caller left the lock half-held). Tests only.
    #[must_use]
    pub fn len(&self) -> usize {
        #[allow(clippy::expect_used)] // test helper; lock poisoning = bug
        self.entries.lock().expect("mutex poisoned").len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        #[allow(clippy::expect_used)]
        let map = self.entries.lock().expect("mutex poisoned");
        Ok(map.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        if value.is_empty() {
            return self.delete(key);
        }
        {
            #[allow(clippy::expect_used)]
            let mut map = self.entries.lock().expect("mutex poisoned");
            map.insert(key.to_string(), value.to_string());
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        {
            #[allow(clippy::expect_used)]
            let mut map = self.entries.lock().expect("mutex poisoned");
            map.remove(key);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn in_memory_set_get_round_trip() {
        let s = InMemorySecretStore::new();
        s.set("key", "secret").unwrap();
        assert_eq!(s.get("key").unwrap(), Some("secret".into()));
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn in_memory_get_missing_is_ok_none() {
        let s = InMemorySecretStore::new();
        assert_eq!(s.get("missing").unwrap(), None);
    }

    #[test]
    fn in_memory_set_empty_deletes() {
        let s = InMemorySecretStore::new();
        s.set("k", "v").unwrap();
        assert_eq!(s.len(), 1);
        s.set("k", "").unwrap();
        assert!(s.is_empty());
    }

    #[test]
    fn in_memory_delete_idempotent() {
        let s = InMemorySecretStore::new();
        s.delete("never-set").unwrap();
        s.set("k", "v").unwrap();
        s.delete("k").unwrap();
        s.delete("k").unwrap();
        assert!(s.is_empty());
    }

    #[test]
    fn in_memory_overwrites_previous_value() {
        let s = InMemorySecretStore::new();
        s.set("k", "old").unwrap();
        s.set("k", "new").unwrap();
        assert_eq!(s.get("k").unwrap(), Some("new".into()));
    }

    #[test]
    fn secret_error_display_includes_message() {
        let e = SecretError::Backend("nope".into());
        assert!(e.to_string().contains("nope"));
    }

    // Real keyring access is gated behind an env var so CI / sandboxed
    // builds don't fail. Set MUXDOCK_TEST_KEYRING=1 to exercise it locally.
    #[test]
    fn keyring_round_trip_when_enabled() {
        if std::env::var_os("MUXDOCK_TEST_KEYRING").is_none()
            && std::env::var_os("DOYEN_TEST_KEYRING").is_none()
        {
            return;
        }
        let s = KeyringSecretStore::new();
        let key = "muxdock-test-keyring-roundtrip";
        s.set(key, "abc").unwrap();
        assert_eq!(s.get(key).unwrap(), Some("abc".into()));
        s.delete(key).unwrap();
        assert_eq!(s.get(key).unwrap(), None);
    }
}
