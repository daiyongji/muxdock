//! `muxdock-core`: pure logic layer.
//!
//! Modules planned for N1: `vt`, `pane`, `profile`, `agent`, `session`.
//! See `docs/superpowers/specs/2026-05-15-rust-iced-rewrite-design.md` §4.1.

pub mod agent;
pub mod agent_bridge;
#[cfg(feature = "json")]
pub mod agent_bridge_mcp;
pub mod agent_dock;
#[cfg(feature = "json")]
pub mod claude_inbox;
pub mod command_palette;
pub mod dock;
pub mod exit;
pub mod git;
pub mod launch_preset;
pub mod mutex_ext;
pub mod open_sessions;
pub mod pathfind;
pub mod pathlink;
pub mod pathopen;
pub mod profile;
pub mod project_catalog;
pub mod project_settings;
pub mod project_view;
pub mod provider;
pub mod scheduled_input;
pub mod session;
#[cfg(feature = "json")]
pub mod session_connect;
pub mod settings;
pub mod ssh_config;
pub mod test_loop;
pub mod tool;
pub mod update;
pub mod vt;

pub use mutex_ext::MutexExt;
pub use vt::mouse::{MouseAction, MouseButton, MouseEvent, encode as encode_mouse};
