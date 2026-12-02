//! Mount Orchestrator tasks through the ordinary PTY and terminal session paths.
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use muxdock_core::agent::AgentAdapter;
use muxdock_core::profile::AgentKind;
use muxdock_core::tool::ToolKind;
use muxdock_core::vt::{ScreenBuffer, ScreenSize};
use muxdock_platform::manager_dispatcher::DispatchTarget;
use muxdock_platform::manager_setup::VerifiedProjectCatalog;
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

use crate::session::{SessionActivity, TerminalRuntime, TerminalSession, spawn_reader_thread};

impl crate::MuxDockApp {
    pub(crate) fn open_interactive_task(
        &mut self,
        store: &FileManagerWorkspaces,
        target: &DispatchTarget,
        catalog: &VerifiedProjectCatalog,
        run: &muxdock_core::manager::Run,
    ) -> Result<usize, String> {
        let window_id = self
            .active_window_id()
            .ok_or("MuxDock window unavailable")?;
        let window = self
            .windows
            .get(&window_id)
            .ok_or("MuxDock window unavailable")?;
        let focused = window.tree.focused().ok_or("muxdock_no_focused_pane")?;
        let window_size = window.window_size;
        let size = self.estimated_grid_for_spawn();
        let (tool, program, mut adapter) = match run.session.agent {
            muxdock_core::manager::Agent::ClaudeCode => (
                ToolKind::ClaudeCode,
                "claude",
                AgentAdapter::for_kind(AgentKind::ClaudeCode),
            ),
            muxdock_core::manager::Agent::Codex => (ToolKind::Codex, "codex", AgentAdapter::Shell),
            muxdock_core::manager::Agent::OpenCode => {
                return Err("OpenCode tasks are not integrated".into());
            }
        };
        let started_at = SystemTime::now();
        let codex_binding = crate::new_codex_binding_for_launch(
            tool,
            &crate::session::DockTarget::Local,
            started_at,
            crate::resolved_codex_dir().as_deref(),
        );
        let terminal = muxdock_platform::manager_native_command::interactive::launch(
            store,
            target,
            catalog,
            size,
            !self.claude_fullscreen,
            !self.codex_fullscreen,
            crate::terminal_appearance(&self.theme),
        )
        .map_err(|error| error.to_string())?;
        let pty = terminal.pty;
        let cwd = terminal.cwd;
        let writer = Arc::new(Mutex::new(pty.writer()));
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: size.cols,
            rows: size.rows,
        })));
        self.apply_screen_config(&screen, tool);
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        adapter.set_captured_cwd(cwd.clone());
        let adapter = Arc::new(Mutex::new(adapter));
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        spawn_reader_thread(
            &pty,
            Arc::clone(&terminal_runtime),
            Arc::clone(&adapter),
            Arc::clone(&writer),
            Arc::clone(&exited),
            Arc::clone(&activity),
            None,
        );
        let session = TerminalSession {
            screen,
            terminal_runtime,
            writer,
            adapter,
            exited,
            activity,
            profile_id: String::new(),
            profile_name: format!("{} task", tool.display_name()),
            tool,
            cwd,
            program: program.into(),
            pty: Some(pty),
            exit_watch_armed: false,
            session_entry_id: run.session.native_session_id.clone(),
            dock_target: crate::session::DockTarget::Local,
            started_at,
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: None,
        };
        let idx = self.install_session(session);
        if let Some(binding) = codex_binding {
            self.dock_polling.codex_bindings.insert(idx, binding);
        }
        let at = self.windows[&window_id]
            .tree
            .tabs_of(focused)
            .map_or(0, |(tabs, _)| tabs.len());
        if let Some(window) = self.windows.get_mut(&window_id) {
            window
                .tree
                .insert_tab(focused, at, crate::session::term_view(idx));
        }
        self.release_manager_browser_keyboard(window_id);
        self.handle_window_resize_for(window_id, window_size);
        Ok(idx)
    }
}
