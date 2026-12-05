use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use iced::window;
use muxdock_core::agent::{AgentAdapter, ProviderEnv};
use muxdock_core::dock::{NodeId, SplitDir, View};
use muxdock_core::project_view::AgentTool;
use muxdock_core::session::SessionStore;

use crate::config;
use crate::session::{
    DockTarget, SessionActivity, TerminalRuntime, TerminalSession, spawn_demo_session,
    spawn_reader_thread, spawn_session_for_profile, spawn_shell_in, term_view, view_sidx,
};
use crate::{MuxDockApp, terminal_appearance};

#[must_use]
const fn tab_selection_changes_terminal(
    tab_count: usize,
    active: usize,
    requested: usize,
) -> Option<bool> {
    if requested >= tab_count {
        return None;
    }
    Some(active != requested)
}

fn tab_selection_cleanup_targets(
    tabs: &[View],
    active: usize,
    requested: usize,
) -> Option<Vec<usize>> {
    tab_selection_changes_terminal(tabs.len(), active, requested).map(|changes_terminal| {
        if changes_terminal {
            tabs.iter().map(view_sidx).collect()
        } else {
            Vec::new()
        }
    })
}

/// Resolve a profile's launch target into a [`DockTarget`] for dock-stat
/// routing. SSH carries the `user@host` arg, port, and remote cwd so the
/// remote helper RPC can compute git/usage/subscription on the right host.
fn dock_target_from_profile(profile: &muxdock_core::profile::Profile) -> DockTarget {
    use muxdock_core::profile::Target;
    match &profile.target {
        Target::Local(_) => DockTarget::Local,
        Target::Ssh(ssh) => DockTarget::Ssh {
            host_arg: ssh.host.clone(),
            port: ssh.port,
            project_path: ssh.cwd.clone(),
        },
        Target::Wsl(w) => DockTarget::Wsl {
            distro: w.distro.clone(),
        },
        Target::Container(_) => DockTarget::Unsupported,
    }
}

impl MuxDockApp {
    pub(crate) fn split_focused_with_profile_id(&mut self, dir: SplitDir, profile_id: &str) {
        let Some(profile) = self.pool.find(profile_id).cloned() else {
            eprintln!("[muxdock] profile {profile_id} not found in pool");
            return;
        };
        let resume = self.session_store.load(profile_id);
        let mut adapter = AgentAdapter::for_kind(profile.agent.kind);
        if !resume.is_empty() {
            eprintln!(
                "[muxdock] priming resume for {profile_id}: id={} cwd={}",
                resume.id, resume.cwd
            );
            adapter.prime_resume(resume);
        }
        let launch = adapter.build_launch(&profile);
        let mut profile_for_spawn = profile;
        profile_for_spawn.agent.args = launch.args;
        profile_for_spawn.agent.env = launch.env;
        if let Some(cmd) = launch.command {
            profile_for_spawn.agent.command = Some(cmd);
        }

        match spawn_session_for_profile(
            &profile_for_spawn,
            self.estimated_grid_for_spawn(),
            !self.claude_fullscreen,
            terminal_appearance(&self.theme),
        ) {
            Ok((writer, pty, screen, profile_name, cwd, program)) => {
                let adapter_arc = Arc::new(Mutex::new(adapter));
                let writer_arc = Arc::new(Mutex::new(writer));
                let disconnect_hint = config::disconnect_hint_for_profile(&profile_for_spawn);
                self.apply_screen_config(
                    &screen,
                    muxdock_core::tool::ToolKind::from(profile_for_spawn.agent.kind),
                );
                if let Ok(mut a) = adapter_arc.lock() {
                    a.set_captured_cwd(cwd.clone());
                }
                let exited = Arc::new(AtomicBool::new(false));
                let activity = Arc::new(SessionActivity::default());
                let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
                spawn_reader_thread(
                    &pty,
                    Arc::clone(&terminal_runtime),
                    Arc::clone(&adapter_arc),
                    Arc::clone(&writer_arc),
                    Arc::clone(&exited),
                    Arc::clone(&activity),
                    disconnect_hint,
                );
                let session = TerminalSession {
                    screen,
                    terminal_runtime,
                    writer: writer_arc,
                    profile_id: profile_id.to_string(),
                    profile_name,
                    tool: muxdock_core::tool::ToolKind::from(profile_for_spawn.agent.kind),
                    cwd,
                    program,
                    adapter: adapter_arc,
                    pty: Some(pty),
                    exited,
                    exit_watch_armed: false,
                    session_entry_id: None,
                    dock_target: dock_target_from_profile(&profile_for_spawn),
                    started_at: std::time::SystemTime::now(),
                    activity,
                    exit_state: None,
                    relaunch: None,
                    live_share: None,
                    live_share_connecting: false,
                    join_share: None,
                    project_share: None,
                };
                let session_idx = self.install_session(session);
                self.win_mut()
                    .tree
                    .split_focused(dir, term_view(session_idx));
                let now_ms = config::epoch_ms();
                self.pool.touch_mru(profile_id, now_ms);
                self.mru_store.save(&self.pool.mru);
            }
            Err(e) => eprintln!("[muxdock] PTY spawn failed: {e}"),
        }
    }

    pub(crate) fn split_focused(&mut self, dir: SplitDir) {
        let (writer, pty, screen, profile_name, cwd, program) = match spawn_demo_session(
            self.estimated_grid_for_spawn(),
            terminal_appearance(&self.theme),
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[muxdock] PTY spawn failed: {e}");
                return;
            }
        };
        let adapter = Arc::new(Mutex::new(AgentAdapter::Shell));
        let writer_arc = Arc::new(Mutex::new(writer));
        self.apply_screen_config(&screen, muxdock_core::tool::ToolKind::Shell);
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        spawn_reader_thread(
            &pty,
            Arc::clone(&terminal_runtime),
            Arc::clone(&adapter),
            Arc::clone(&writer_arc),
            Arc::clone(&exited),
            Arc::clone(&activity),
            None,
        );
        let session = TerminalSession {
            screen,
            terminal_runtime,
            writer: writer_arc,
            profile_id: String::new(),
            profile_name,
            tool: muxdock_core::tool::ToolKind::Shell,
            cwd,
            program,
            adapter,
            pty: Some(pty),
            exited,
            exit_watch_armed: false,
            session_entry_id: None,
            dock_target: DockTarget::Local,
            started_at: std::time::SystemTime::now(),
            activity,
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: None,
        };
        let session_idx = self.install_session(session);
        self.win_mut()
            .tree
            .split_focused(dir, term_view(session_idx));
    }

    pub(crate) fn install_session(&mut self, mut session: TerminalSession) -> usize {
        session.arm_exit_watcher();
        let cache_document = crate::session_cache::Document {
            key: String::new(),
            title: session.profile_name.clone(),
            source: session.tool.display_name().to_owned(),
            project: session
                .relaunch
                .as_ref()
                .and_then(|relaunch| relaunch.project.clone()),
            tool: match session.tool {
                muxdock_core::tool::ToolKind::ClaudeCode => Some(AgentTool::ClaudeCode),
                muxdock_core::tool::ToolKind::Codex => Some(AgentTool::Codex),
                muxdock_core::tool::ToolKind::OpenCode => Some(AgentTool::OpenCode),
                muxdock_core::tool::ToolKind::Shell => None,
            },
            session_id: session.session_entry_id.clone(),
            updated_ms: crate::session_cache::epoch_ms(),
            text: String::new(),
            truncated: false,
            stamp: String::new(),
        };
        let cache_key = self.session_cache.register(cache_document, &session.screen);
        let idx = if let Some(slot) = self.sessions.iter().position(Option::is_none) {
            self.session_connect_remove_session(slot);
            self.sessions[slot] = Some(session);
            slot
        } else {
            self.sessions.push(Some(session));
            self.sessions.len() - 1
        };
        self.terminal_states
            .insert(idx, muxdock_ui::new_state_handle());
        self.session_cache_keys.insert(idx, cache_key);
        // A reused slot must not inherit the previous session's cached dock
        // state: clear all per-session maps (git/usage stats, status hint,
        // remote session id, Codex binding) so the dock shows nothing for this
        // index until the next refresh populates it for the new session.
        self.dock_polling.remove_session(idx);
        let size = self.win().window_size;
        // TODO(N10): best-effort window id; replace once iced tags untagged
        // events with the originating window::Id (see spec 2026-05-26-window-routing-design).
        if let Some(id) = self
            .main_window
            .or_else(|| self.windows.keys().next().copied())
        {
            self.handle_window_resize_for(id, size);
        }
        // A new session changes the agent dock contents. Rebuild now
        // (event-driven) rather than polling every tick.
        if self
            .windows
            .values()
            .any(crate::WindowState::agent_dock_visible)
        {
            self.rebuild_agent_dock_entries();
        }
        idx
    }

    /// Close an entire pane: tear down every session it hosts and remove
    /// the leaf. No caller yet in Slice 2 (the context menu / a future
    /// "close pane" keybind will use it); kept as the natural counterpart
    /// to `close_tab`.
    #[allow(dead_code)]
    pub(crate) fn close_pane(&mut self, leaf: NodeId) {
        // Tear down every session hosted in this leaf's tab group, then
        // close the tabs (the last close collapses/removes the leaf, or
        // reverts the root to empty-state).
        let sids: Vec<usize> = self
            .win()
            .tree
            .tabs_of(leaf)
            .map_or_default(|(tabs, _)| tabs.iter().map(view_sidx).collect());
        for s in &sids {
            self.enqueue_session_close(*s);
        }
        let mut n = self.win().tree.tabs_of(leaf).map_or(0, |(t, _)| t.len());
        while n > 0 {
            self.win_mut().tree.close_view(leaf, n - 1);
            n -= 1;
        }
    }

    pub(crate) fn close_focused(&mut self) {
        let Some(window_id) = self.active_window_id() else {
            return;
        };
        let Some(leaf) = self.win().tree.focused() else {
            return;
        };
        if let Some((_, active)) = self.win().tree.tabs_of(leaf) {
            self.close_tab(window_id, leaf, active);
        }
    }

    /// Activate tab `idx` of `leaf` in `window_id`'s tree. The window is
    /// explicit (not the focused window) because the `leaf` `NodeId` is an
    /// arena index valid only in *that* window's tree — routing it to the
    /// focused window (which may differ mid-drag, before the OS focus event
    /// lands) would index out of bounds and panic. `has_node` guards a stale
    /// id within the right window too.
    pub(crate) fn select_tab(&mut self, window_id: window::Id, leaf: NodeId, idx: usize) {
        let Some(cleanup_targets) = self
            .windows
            .get(&window_id)
            .filter(|win| win.tree().has_node(leaf))
            .and_then(|win| win.tree().tabs_of(leaf))
            .and_then(|(tabs, active)| tab_selection_cleanup_targets(tabs, active, idx))
        else {
            return;
        };
        // A captured tab-bar release may never reach the old terminal widget.
        // End transient gestures only in the leaf whose reusable widget slot
        // changes identity. Another split may already have received a newer
        // terminal press in the same iced event batch. A same-tab Focus also
        // preserves the gesture that the press just started.
        if !cleanup_targets.is_empty() {
            self.clear_terminal_preedits_for_indices(cleanup_targets.iter().copied());
            self.clear_terminal_drags_for_indices(cleanup_targets);
        }
        {
            let Some(win) = self.windows.get_mut(&window_id) else {
                return;
            };
            let tree = win.tree_mut();
            tree.set_active_tab(leaf, idx);
            tree.focus(leaf);
        }
        self.sync_tab_to_leaf_grid(window_id, leaf, idx);
    }

    pub(crate) fn close_tab(&mut self, window_id: window::Id, leaf: NodeId, idx: usize) {
        let Some(win) = self.windows.get_mut(&window_id) else {
            return;
        };
        if !win.tree().has_node(leaf) {
            return;
        }
        // Read the session index of the tab being closed before removing
        // it, so we can tear down its PTY. `close_view` handles the
        // active-index adjustment and collapses the leaf when empty.
        let session_idx = win
            .tree()
            .tabs_of(leaf)
            .and_then(|(tabs, _)| tabs.get(idx))
            .map(view_sidx);
        match win.tree_mut().close_view(leaf, idx) {
            Some(_) => {}
            None => return, // out of range / split node
        }
        if let Some(s) = session_idx {
            self.persist_and_drop_session(s);
        }
    }

    pub(crate) fn new_tab_in_focused(&mut self) {
        let Some(focused) = self.win().tree.focused() else {
            return;
        };
        let session_idx = match self.pool.profiles.first().map(|p| p.id.clone()) {
            Some(id) => self.spawn_session_for_profile_id(&id),
            None => self.spawn_fallback_session(),
        };
        let Some(session_idx) = session_idx else {
            return;
        };
        // Append after the current tabs (fills the empty-state leaf when
        // the focused pane has none). `insert_tab` makes it active.
        let at = self.win().tree.tabs_of(focused).map_or(0, |(t, _)| t.len());
        self.win_mut()
            .tree
            .insert_tab(focused, at, term_view(session_idx));
        if let Some(window_id) = self.active_window_id() {
            self.sync_tab_to_leaf_grid(window_id, focused, at);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn new_tab_in_focused_with_profile(&mut self, profile_id: &str) {
        let Some(focused) = self.win().tree.focused() else {
            self.split_focused_with_profile_id(SplitDir::Horizontal, profile_id);
            return;
        };
        let Some(session_idx) = self.spawn_session_for_profile_id(profile_id) else {
            return;
        };
        let at = self.win().tree.tabs_of(focused).map_or(0, |(t, _)| t.len());
        self.win_mut()
            .tree
            .insert_tab(focused, at, term_view(session_idx));
        if let Some(window_id) = self.active_window_id() {
            self.sync_tab_to_leaf_grid(window_id, focused, at);
        }
    }

    pub(crate) fn spawn_session_for_profile_id(&mut self, profile_id: &str) -> Option<usize> {
        let profile = self.pool.find(profile_id)?.clone();
        let resume = self.session_store.load(profile_id);
        let mut adapter = AgentAdapter::for_kind(profile.agent.kind);
        if !resume.is_empty() {
            adapter.prime_resume(resume);
        }
        let mut launch = adapter.build_launch(&profile);

        if let Some(ref provider_id) = profile.agent.provider
            && let Some(provider) = self.provider_pool.find(provider_id)
        {
            let api_key = self
                .secret_store
                .get(&format!("provider:{provider_id}"))
                .ok()
                .flatten()
                .unwrap_or_default();
            let model = profile
                .agent
                .model
                .clone()
                .unwrap_or_else(|| provider.default_model.clone());
            let penv = ProviderEnv {
                api_key,
                base_url: provider.base_url.clone(),
                model,
            };
            AgentAdapter::inject_provider(&mut launch, profile.agent.kind, &penv);
        }

        let mut p = profile;
        p.agent.args = launch.args;
        p.agent.env = launch.env;
        if let Some(cmd) = launch.command {
            p.agent.command = Some(cmd);
        }
        let (writer, pty, screen, profile_name, cwd, program) = spawn_session_for_profile(
            &p,
            self.estimated_grid_for_spawn(),
            !self.claude_fullscreen,
            terminal_appearance(&self.theme),
        )
        .ok()?;
        let adapter_arc = Arc::new(Mutex::new(adapter));
        if let Ok(mut a) = adapter_arc.lock() {
            a.set_captured_cwd(cwd.clone());
        }
        let writer_arc = Arc::new(Mutex::new(writer));
        let disconnect_hint = config::disconnect_hint_for_profile(&p);
        self.apply_screen_config(&screen, muxdock_core::tool::ToolKind::from(p.agent.kind));
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        spawn_reader_thread(
            &pty,
            Arc::clone(&terminal_runtime),
            Arc::clone(&adapter_arc),
            Arc::clone(&writer_arc),
            Arc::clone(&exited),
            Arc::clone(&activity),
            disconnect_hint,
        );
        let session = TerminalSession {
            screen,
            terminal_runtime,
            writer: writer_arc,
            profile_id: profile_id.to_string(),
            profile_name,
            tool: muxdock_core::tool::ToolKind::from(p.agent.kind),
            cwd,
            program,
            adapter: adapter_arc,
            pty: Some(pty),
            exited,
            exit_watch_armed: false,
            session_entry_id: None,
            dock_target: dock_target_from_profile(&p),
            started_at: std::time::SystemTime::now(),
            activity,
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: None,
        };
        let idx = self.install_session(session);
        self.pool.touch_mru(profile_id, config::epoch_ms());
        self.mru_store.save(&self.pool.mru);
        Some(idx)
    }

    pub(crate) fn spawn_fallback_session(&mut self) -> Option<usize> {
        self.spawn_shell_session(None).ok()
    }

    /// Opens a plain shell, started in `cwd` when given, as a new tab of the
    /// focused pane (UI tests, ADR-0268).
    pub(crate) fn new_shell_tab_in_focused(
        &mut self,
        cwd: Option<&std::path::Path>,
    ) -> Result<usize, String> {
        let focused = self.win().tree.focused().ok_or("no pane has focus")?;
        let session_idx = self.spawn_shell_session(cwd)?;
        let at = self.win().tree.tabs_of(focused).map_or(0, |(t, _)| t.len());
        self.win_mut()
            .tree
            .insert_tab(focused, at, term_view(session_idx));
        if let Some(window_id) = self.active_window_id() {
            self.sync_tab_to_leaf_grid(window_id, focused, at);
        }
        Ok(session_idx)
    }

    /// A plain shell session, started in `cwd` when given.
    fn spawn_shell_session(&mut self, cwd: Option<&std::path::Path>) -> Result<usize, String> {
        let (writer, pty, screen, profile_name, cwd, program) = spawn_shell_in(
            self.estimated_grid_for_spawn(),
            terminal_appearance(&self.theme),
            cwd,
        )?;
        let adapter = Arc::new(Mutex::new(AgentAdapter::Shell));
        let writer_arc = Arc::new(Mutex::new(writer));
        self.apply_screen_config(&screen, muxdock_core::tool::ToolKind::Shell);
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        spawn_reader_thread(
            &pty,
            Arc::clone(&terminal_runtime),
            Arc::clone(&adapter),
            Arc::clone(&writer_arc),
            Arc::clone(&exited),
            Arc::clone(&activity),
            None,
        );
        let session = TerminalSession {
            screen,
            terminal_runtime,
            writer: writer_arc,
            profile_id: String::new(),
            profile_name,
            tool: muxdock_core::tool::ToolKind::Shell,
            cwd,
            program,
            adapter,
            pty: Some(pty),
            exited,
            exit_watch_armed: false,
            session_entry_id: None,
            dock_target: DockTarget::Local,
            started_at: std::time::SystemTime::now(),
            activity,
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: None,
        };
        Ok(self.install_session(session))
    }

    pub(crate) fn focus_neighbour(&mut self, dir: SplitDir, forward: bool) {
        let Some(focused) = self.win().tree.focused() else {
            return;
        };
        if let Some(neighbour) = self.win().tree.spatial_neighbor(focused, dir, forward) {
            self.win_mut().tree.focus(neighbour);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{tab_selection_changes_terminal, tab_selection_cleanup_targets};
    use crate::session::term_view;

    #[test]
    fn same_tab_focus_preserves_the_gesture_started_by_that_press() {
        assert_eq!(tab_selection_changes_terminal(3, 1, 1), Some(false));
        assert_eq!(tab_selection_changes_terminal(3, 1, 2), Some(true));
        assert_eq!(tab_selection_changes_terminal(3, 1, 3), None);
    }

    #[test]
    fn tab_identity_change_cleans_only_its_leaf_sessions() {
        let leaf_a = [term_view(10), term_view(11)];
        let leaf_b_session = 20;

        let cleanup = tab_selection_cleanup_targets(&leaf_a, 0, 1)
            .expect("second tab is valid and changes identity");
        assert_eq!(cleanup, vec![10, 11]);
        assert!(!cleanup.contains(&leaf_b_session));
        assert!(
            tab_selection_cleanup_targets(&leaf_a, 1, 1)
                .expect("active tab remains a valid selection")
                .is_empty()
        );
        assert!(tab_selection_cleanup_targets(&leaf_a, 1, 2).is_none());
    }
}
