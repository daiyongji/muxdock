//! `muxdock-platform` — Windows / macOS abstractions for the rest of the
//! workspace.
//!
//! Modules:
//! - [`paths`] — config / data / cache / crash dir lookups via `dirs`.
//! - [`pty`] — pseudo-terminal trait + cross-platform impl (`portable-pty`).
//! - [`secrets`] — credential storage trait + cross-platform impl (`keyring`).
//! - [`ssh`] — system OpenSSH binary location.
//! - [`launch`] — profile / project launch command planning.
//! - `open_external` — open URLs / files in the system handler (`desktop` feature).
//! - [`ui_hints`] — platform window-control placement + modifier labels.
//!
//! Per spec §4.2, `#[cfg(windows)]` / `#[cfg(target_os = "macos")]` is
//! confined to this crate. The third-party crates carry that platform
//! dispatch internally; we avoid cfg in our own code unless absolutely
//! necessary (`ssh.rs`, `launch.rs`, and `open_external.rs` need it for path /
//! command differences).

// pedantic / nursery lints that fight the trait-heavy shape of this crate:
// - `missing_errors_doc` — every Result-returning trait method would need
//   one; the surface is small and the errors are uniformly modeled.
// - `too_long_first_doc_paragraph` — module docs intentionally lead with
//   a one-paragraph summary; splitting fragments the table-of-contents.
// - `doc_markdown` — most identifiers in our docs are already wrapped;
//   the few that aren't are well-known terms (UUID, OpenSSH, etc.).
#![allow(
    clippy::missing_errors_doc,
    clippy::too_long_first_doc_paragraph,
    clippy::doc_markdown
)]

pub mod agent_bridge_launch;
pub mod app_scope;
#[cfg(feature = "desktop")]
pub mod application_icon;
pub mod client_executor;
#[cfg(feature = "desktop")]
pub mod clipboard;
#[cfg(feature = "desktop")]
pub mod computer_use;
#[cfg(feature = "desktop")]
pub mod fonts;
pub mod fs_browse;
pub mod git;
pub mod git_watch;
pub mod hidden_common_prompts;
pub mod host_service;
pub mod launch;
pub mod launch_config;
pub mod manager_activity;
mod manager_claude_hooks;
mod manager_context_sources;
pub mod manager_decisions;
#[cfg(test)]
mod manager_dependency_store_tests;
pub(crate) mod manager_directory_coordinator;
pub mod manager_dispatcher;
pub mod manager_execution;
pub(crate) mod manager_home;
pub mod manager_intents;
pub mod manager_local_directory;
pub mod manager_native_command;
pub mod manager_native_manager;
pub mod manager_native_session;
pub mod manager_native_terminal;
pub(crate) mod manager_native_transport;
#[cfg(test)]
mod manager_owned_test_fixture;
pub mod manager_planning;
pub mod manager_project_context;
pub mod manager_read;
mod manager_receipt_directory;
pub mod manager_receipts;
pub mod manager_requests;
pub mod manager_session_host;
pub(crate) mod manager_session_mcp;
pub mod manager_setup;
pub mod manager_store;
pub(crate) mod manager_worker_protocol;
pub mod manager_workspace_store;
#[cfg(feature = "desktop")]
pub mod mouse;
pub mod mru_store;
#[cfg(feature = "desktop")]
pub mod open_external;
pub mod path_translate;
pub mod paths;
pub mod proc_kill;
pub mod project_catalog_store;
pub mod project_native_session;
pub mod pty;
pub mod recent_live_shares;
pub mod recent_locations;
pub mod recent_store;
pub mod relaunch;
pub mod remote;
pub mod remote_shell;
pub mod scheduled_input;
pub mod secrets;
pub mod session_catalog_store;
pub mod session_store;
pub mod settings;
#[cfg(feature = "desktop")]
pub mod share;
pub mod ssh;
pub mod ssh_probe;
#[cfg(feature = "desktop")]
pub mod terminal_surface;
pub mod test_hint_store;
#[cfg(feature = "desktop")]
pub mod text_edit;
pub mod ui_hints;
#[cfg(feature = "desktop")]
pub mod update;
#[cfg(feature = "desktop")]
pub mod window_frame;
#[cfg(feature = "desktop")]
pub mod window_occlusion;

pub use fs_browse::{BrowseError, DirEntry, DirSource};
pub use git::read_git_info;
pub use git_watch::read_git_info_when_changed;
pub use hidden_common_prompts::{
    FileHiddenCommonPrompts, HIDDEN_COMMON_PROMPTS_CAP, HiddenCommonPrompt, HiddenCommonPromptScope,
};
pub use launch::{
    ResolvedLaunch, TerminalAppearance, command_for_new_project_session,
    command_for_new_project_session_with_terminal_appearance, command_for_profile,
    command_for_profile_with_terminal_appearance, command_for_project_session,
    command_for_project_session_with_terminal_appearance, fallback_command,
    fallback_command_with_terminal_appearance,
};
pub use launch_config::{FileLaunchConfig, LaunchConfigFile};
#[cfg(feature = "desktop")]
pub use mouse::{event_left_button_down, wheel_scroll_lines};
pub use mru_store::FileMruStore;
#[cfg(feature = "desktop")]
pub use open_external::{OpenExternal, SystemOpener, open_url};
pub use paths::{cache_dir, config_dir, crash_dir, data_dir, migrate_legacy_dirs};
pub use proc_kill::{
    KillGuard, arm_kill, configure_background_command, configure_detached_command, kill_pid,
    output_with_deadline,
};
pub use project_catalog_store::{
    CatalogCommit, CatalogMutation, CatalogSnapshot, CatalogStoreError, FileProjectCatalog,
};
pub use pty::{Pty, PtyError, PtySize, SpawnConfig, spawn_pty};
pub use recent_live_shares::{
    FileRecentLiveShares, RECENT_LIVE_SHARES_CAP, RecentLiveShare, live_share_invite_secret_key,
};
pub use recent_locations::{FileRecentLocations, RECENT_LOCATIONS_CAP, RecentLocation};
pub use recent_store::{FileRecentStore, RECENT_CAP, RecentLaunch};
pub use relaunch::RelaunchInfo;
pub use scheduled_input::{FileScheduledInputStore, SCHEDULED_INPUT_CAP};
pub use secrets::{InMemorySecretStore, KeyringSecretStore, SecretError, SecretStore};
pub use session_catalog_store::FileSessionCatalogStore;
pub use session_store::FileSessionStore;
pub use settings::FileSettings;
#[cfg(feature = "desktop")]
pub use share::share_file;
pub use ssh::{connection_sharing_args, system_ssh_path};
pub use ssh_probe::{SshProbePlan, SshProbeResult, plan_ssh_probe, probe_ssh_host};
pub use test_hint_store::FileTestHintStore;
pub use ui_hints::{
    MACOS_HINTS, PlatformUiHints, WINDOWS_HINTS, WindowControlPlacement, platform_ui_hints,
};
#[cfg(feature = "desktop")]
pub use window_frame::{
    NATIVE_WINDOW_FRAME_ACTIONS, WindowFrameAction, WindowFrameEdge, begin_window_frame_action,
};
#[cfg(feature = "desktop")]
pub use window_occlusion::{WindowOcclusionTarget, window_fully_occluded};
