//! `muxdock-core::profile` — TOML-driven profile schema, lenient loader,
//! and pool (catalog + MRU).
//!
//! Translated from `src/profile/{profile,loader}.{hpp,cpp}` and
//! `src/ui/profile_pool.{hpp,cpp}` at commit `0ae5368`.
//!
//! Module layout:
//! - [`schema`] — `Profile`, `Target` enum, `Agent`, `Startup`, `Shell`.
//! - [`loader`] — `parse_profiles(&str) -> ParseResult` (lenient: collects
//!   per-field errors, returns partial results).
//! - [`pool`] — `ProfilePool` (profiles + MRU), pure-data type. Filesystem
//!   binding lives in `muxdock-platform` (N2).

pub mod loader;
pub mod pool;
pub mod schema;

pub use loader::{LoadError, LoadResult, parse_profiles};
pub use pool::ProfilePool;
pub use schema::{
    Agent, AgentKind, ContainerTarget, LocalTarget, Profile, Shell, Split, SshTarget, Startup,
    Target, TargetKind, WslTarget,
};
