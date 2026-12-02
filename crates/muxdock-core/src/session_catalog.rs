//! User-controlled, provider-neutral Session Catalog records.
//!
//! Catalog entries are descriptive publication records. They are not routing
//! authority: a live relay still binds exact endpoint/session/run identities.

use serde::{Deserialize, Serialize};

/// Maximum UTF-8 bytes in a user-supplied catalog role.
pub const MAX_ROLE_BYTES: usize = 64;
/// Maximum UTF-8 bytes in a user-supplied catalog purpose.
pub const MAX_PURPOSE_BYTES: usize = 256;

/// One explicitly published session in the user's catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCatalogEntry {
    /// Exact provider/session identity. This is not a display name.
    pub session_id: String,
    /// Exact execution generation associated with the publication.
    pub run_id: String,
    /// User-supplied role such as `frontend` or `backend`.
    #[serde(default)]
    pub role: String,
    /// User-supplied short work description.
    #[serde(default)]
    pub purpose: String,
}

impl SessionCatalogEntry {
    /// Construct a validated catalog record.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogEntryError`] when identity or metadata is empty,
    /// contains control characters, or exceeds its bound.
    pub fn new(
        session_id: impl Into<String>,
        run_id: impl Into<String>,
        role: impl Into<String>,
        purpose: impl Into<String>,
    ) -> Result<Self, CatalogEntryError> {
        let entry = Self {
            session_id: session_id.into(),
            run_id: run_id.into(),
            role: role.into(),
            purpose: purpose.into(),
        };
        entry.validate()?;
        Ok(entry)
    }

    /// Validate the exact identity and user-visible metadata.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogEntryError`] for invalid fields.
    pub fn validate(&self) -> Result<(), CatalogEntryError> {
        validate_required("session_id", &self.session_id)?;
        validate_required("run_id", &self.run_id)?;
        validate_optional("role", &self.role, MAX_ROLE_BYTES)?;
        validate_optional("purpose", &self.purpose, MAX_PURPOSE_BYTES)
    }
}

/// Catalog record validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogEntryError {
    /// A required or optional field contains a control character or is empty
    /// where a required identity is expected.
    InvalidField(&'static str),
    /// A field exceeds its UTF-8 byte bound.
    FieldTooLong {
        field: &'static str,
        max_bytes: usize,
    },
}

impl std::fmt::Display for CatalogEntryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid catalog field: {field}"),
            Self::FieldTooLong { field, max_bytes } => {
                write!(f, "catalog field {field} exceeds {max_bytes} bytes")
            }
        }
    }
}

impl std::error::Error for CatalogEntryError {}

fn validate_required(field: &'static str, value: &str) -> Result<(), CatalogEntryError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(CatalogEntryError::InvalidField(field));
    }
    Ok(())
}

fn validate_optional(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), CatalogEntryError> {
    if value.chars().any(char::is_control) {
        return Err(CatalogEntryError::InvalidField(field));
    }
    if value.len() > max_bytes {
        return Err(CatalogEntryError::FieldTooLong { field, max_bytes });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::needless_borrows_for_generic_args,
        clippy::unwrap_used
    )]

    use super::*;

    #[test]
    fn catalog_entry_round_trips_and_validates_metadata() {
        let entry = SessionCatalogEntry::new("session", "run", "frontend", "React login")
            .expect("valid catalog entry");
        let json = serde_json::to_string(&entry).expect("serialize");
        assert_eq!(
            serde_json::from_str::<SessionCatalogEntry>(&json).unwrap(),
            entry
        );
    }

    #[test]
    fn catalog_entry_rejects_control_and_oversized_fields() {
        assert!(matches!(
            SessionCatalogEntry::new("session\n", "run", "", ""),
            Err(CatalogEntryError::InvalidField("session_id"))
        ));
        assert!(matches!(
            SessionCatalogEntry::new("session", "run", "x".repeat(MAX_ROLE_BYTES + 1), ""),
            Err(CatalogEntryError::FieldTooLong { field: "role", .. })
        ));
    }
}
