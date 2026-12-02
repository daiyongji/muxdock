//! Unified settings model + catalog (N20). Pure: no file or keyring I/O.
//!
//! `Settings` mirrors the user-tunable `config.toml` fields; `catalog()`
//! describes how they render; `FileSettings` (muxdock-platform) does the I/O.
//! See spec 2026-07-01-settings-ui-design.

pub mod catalog;
pub mod model;
pub mod search;
pub mod shortcuts;

pub use catalog::{
    Apply, Category, CategoryId, Choice, EmbeddedKind, Field, FieldKind, Section, SectionBody,
    StaticKind, all_fields, catalog,
};
pub use model::{
    FONT_SIZE_MAX, FONT_SIZE_MIN, FieldId, FieldValue, LiveShareTransportPolicy, Settings,
    SettingsError, UiLanguage, field_value, set_field,
};
pub use search::search_catalog;
pub use shortcuts::{Shortcut, shortcut_catalog};
