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
pub mod manager;
pub mod manager_command;
pub mod manager_dependencies;
pub mod manager_directory;
pub mod manager_dispatch;
pub mod manager_intent;
pub mod manager_messages;
pub mod manager_observation;
pub mod manager_receipt_location;
pub mod manager_session;
pub mod manager_worker_protocol;
pub mod manager_workspace;
pub mod mutex_ext;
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
pub mod session_catalog;
#[cfg(feature = "json")]
pub mod session_link;
pub mod session_link_state;
pub mod settings;
pub mod ssh_config;
pub mod test_loop;
pub mod tool;
pub mod update;
pub mod vt;

pub use mutex_ext::MutexExt;
pub use vt::mouse::{MouseAction, MouseButton, MouseEvent, encode as encode_mouse};
