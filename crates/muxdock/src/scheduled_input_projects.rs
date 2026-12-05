//! Project context and explicit project-opening actions for scheduled input.

use chrono::TimeZone;
use iced::{Task, window};
use muxdock_core::project_view::{AgentTool, Project, ProjectTarget};
use muxdock_core::scheduled_input::{ScheduledInput, ScheduledInputState, ScheduledProject};
use muxdock_ui::scheduled_input::{
    ScheduledInventoryRow, ScheduledInventoryView, ScheduledResumeTarget,
};

use crate::{Message, MuxDockApp, PendingRecent, session};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScheduledSessionOpen {
    Focus(usize),
    Resume {
        id: String,
        agent: AgentTool,
        project: ScheduledProject,
    },
    Unavailable,
}

struct ScheduledContextUpdate {
    index: usize,
    project: Option<ScheduledProject>,
    session_id: Option<String>,
}

fn valid_session_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= 256
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl MuxDockApp {
    pub(crate) fn scheduled_project_snapshot(&self, index: usize) -> Option<ScheduledProject> {
        let session = self.sessions.get(index)?.as_ref()?;
        if session.is_relay() {
            return None;
        }
        let project = if let Some(project) = session
            .relaunch
            .as_ref()
            .and_then(|launch| launch.project.clone())
        {
            project
        } else {
            let (path, target) = match &session.dock_target {
                session::DockTarget::Local => (session.cwd.clone(), ProjectTarget::Local),
                session::DockTarget::Wsl { distro } => {
                    let profile = self.pool.find(&session.profile_id)?;
                    let muxdock_core::profile::Target::Wsl(target) = &profile.target else {
                        return None;
                    };
                    (
                        target.cwd.clone(),
                        ProjectTarget::Wsl {
                            distro: distro.clone(),
                        },
                    )
                }
                session::DockTarget::Ssh {
                    host_arg,
                    port,
                    project_path,
                } => {
                    let (user, host) = host_arg.rsplit_once('@').unwrap_or(("", host_arg));
                    (
                        project_path.clone(),
                        ProjectTarget::Ssh {
                            host: host.to_owned(),
                            user: user.to_owned(),
                            port: *port,
                        },
                    )
                }
                session::DockTarget::Unsupported => return None,
            };
            Project {
                name: Self::session_label(session),
                path,
                target,
            }
        };
        let mut snapshot = ScheduledProject::from_project(None, &project);
        if let Some(configured) = self
            .resolved_projects
            .iter()
            .find(|configured| snapshot.matches_project(&configured.project))
        {
            snapshot.project_id = Some(configured.id.clone());
            snapshot.name.clone_from(&configured.project.name);
        }
        Some(snapshot)
    }

    fn scheduled_source_session(&self, schedule: &ScheduledInput) -> Option<usize> {
        let session = self.sessions.get(schedule.session_idx)?.as_ref()?;
        let started_ms = session
            .started_at
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())?;
        ((session.pty.is_some() || session.join_share.is_some())
            && session.project_share.is_none()
            && Self::scheduled_tool_wire(session.tool) == schedule.tool
            && Self::scheduled_session_token(session) == schedule.session_token
            && started_ms
                <= schedule
                    .repeat
                    .as_ref()
                    .map_or(schedule.created_at_ms, |repeat| repeat.bound_at_ms))
        .then_some(schedule.session_idx)
    }

    pub(crate) fn scheduled_original_session(&self, schedule: &ScheduledInput) -> Option<usize> {
        self.scheduled_source_session(schedule).filter(|index| {
            self.sessions[*index]
                .as_ref()
                .is_some_and(Self::schedule_capable)
                && self.locate_terminal(*index).is_some()
        })
    }

    pub(crate) fn scheduled_native_session_id(&self, index: usize) -> Option<String> {
        let session = self.sessions.get(index)?.as_ref()?;
        let id = if session.tool == muxdock_core::tool::ToolKind::Codex {
            self.dock_polling.codex_bindings.get(&index).map_or_else(
                || self.palette_session_id(index, session),
                |binding| binding.locked_id().map(str::to_owned),
            )
        } else {
            self.dock_polling
                .remote_session_ids
                .get(&index)
                .cloned()
                .or_else(|| self.palette_session_id(index, session))
        };
        id.filter(|id| valid_session_id(id))
    }

    fn scheduled_session_open_plan(&self, schedule: &ScheduledInput) -> ScheduledSessionOpen {
        if let Some(index) = self.scheduled_original_session(schedule)
            && schedule
                .session_id
                .as_ref()
                .is_none_or(|id| self.scheduled_native_session_id(index).as_ref() == Some(id))
        {
            return ScheduledSessionOpen::Focus(index);
        }
        let Some(id) = schedule
            .session_id
            .as_ref()
            .filter(|id| valid_session_id(id))
        else {
            return ScheduledSessionOpen::Unavailable;
        };
        let Some(project) = schedule
            .project
            .clone()
            .filter(|project| !project.path.trim().is_empty())
        else {
            return ScheduledSessionOpen::Unavailable;
        };
        let Some(agent) = muxdock_core::launch_preset::agent_from_wire(&schedule.tool) else {
            return ScheduledSessionOpen::Unavailable;
        };
        for (index, session) in self.sessions.iter().enumerate() {
            let Some(session) = session.as_ref() else {
                continue;
            };
            if Self::schedule_capable(session)
                && Self::scheduled_tool_wire(session.tool) == schedule.tool
                && self.locate_terminal(index).is_some()
                && self.scheduled_native_session_id(index).as_ref() == Some(id)
                && self
                    .scheduled_project_snapshot(index)
                    .is_some_and(|candidate| candidate.matches_project(&project.as_project()))
            {
                return ScheduledSessionOpen::Focus(index);
            }
        }
        ScheduledSessionOpen::Resume {
            id: id.clone(),
            agent,
            project,
        }
    }

    fn scheduled_effective_project(&self, schedule: &ScheduledInput) -> Option<ScheduledProject> {
        schedule.project.clone().or_else(|| {
            self.scheduled_original_session(schedule)
                .and_then(|index| self.scheduled_project_snapshot(index))
        })
    }

    fn scheduled_existing_project_session(
        &self,
        project: &ScheduledProject,
        agent: &AgentTool,
    ) -> Option<usize> {
        self.sessions
            .iter()
            .enumerate()
            .find_map(|(index, session)| {
                let session = session.as_ref()?;
                (Self::schedule_capable(session)
                    && session.tool == muxdock_core::tool::ToolKind::from(agent.clone())
                    && self.locate_terminal(index).is_some()
                    && self
                        .scheduled_project_snapshot(index)
                        .is_some_and(|snapshot| snapshot.matches_project(&project.as_project())))
                .then_some(index)
            })
    }

    fn scheduled_context_updates(&self) -> Vec<ScheduledContextUpdate> {
        self.scheduled_inputs
            .iter()
            .enumerate()
            .filter(|(_, schedule)| {
                schedule.project.is_none()
                    || schedule.session_id.is_none()
                    || schedule.state.is_active()
            })
            .filter_map(|(index, schedule)| {
                let source = self.scheduled_source_session(schedule)?;
                let project = if schedule.project.is_none() {
                    self.scheduled_project_snapshot(source)
                } else {
                    None
                };
                let session_id = self.scheduled_native_session_id(source).filter(|id| {
                    (schedule.session_id.is_none() || schedule.state.is_active())
                        && schedule.session_id.as_ref() != Some(id)
                });
                (project.is_some() || session_id.is_some()).then_some(ScheduledContextUpdate {
                    index,
                    project,
                    session_id,
                })
            })
            .collect()
    }

    pub(crate) fn hydrate_scheduled_project_context(&mut self) {
        let additions = self.scheduled_context_updates();
        if additions.is_empty() {
            return;
        }
        for update in additions {
            if let Some(project) = update.project {
                self.scheduled_inputs[update.index].project = Some(project);
            }
            if let Some(session_id) = update.session_id {
                self.scheduled_inputs[update.index].session_id = Some(session_id);
            }
        }
        self.persist_scheduled_inputs();
    }

    /// A relay tab reconnected in place (ADR-0247): scheduled input bound to
    /// the old tab follows the new one. The replacement keeps the old start
    /// time and share id, so only records with that exact token move.
    pub(crate) fn move_scheduled_inputs(&mut self, from: usize, to: usize) {
        let Some(token) = self
            .sessions
            .get(to)
            .and_then(Option::as_ref)
            .map(Self::scheduled_session_token)
        else {
            return;
        };
        let mut moved = false;
        for item in &mut self.scheduled_inputs {
            if item.session_idx == from && item.session_token == token {
                item.session_idx = to;
                moved = true;
            }
        }
        if moved {
            self.persist_scheduled_inputs();
        }
    }

    pub(crate) fn scheduled_inventory_view(&self) -> ScheduledInventoryView {
        let rows = self
            .scheduled_inputs
            .iter()
            .map(|schedule| {
                let project = self.scheduled_effective_project(schedule);
                let session_open = self.scheduled_session_open_plan(schedule);
                let (prefix, time) = if schedule.repeat.is_some()
                    && schedule.state == ScheduledInputState::Cancelled
                {
                    ("Stopped at:", schedule.due_at_ms)
                } else if schedule.is_completed_plan() {
                    ("Completed at:", schedule.due_at_ms)
                } else if schedule.repeat.is_some() {
                    ("Next send:", schedule.due_at_ms)
                } else if schedule.state == ScheduledInputState::Sent {
                    ("Sent at", schedule.sent_at_ms.unwrap_or(schedule.due_at_ms))
                } else {
                    ("Scheduled for:", schedule.due_at_ms)
                };
                let time = chrono::Local
                    .timestamp_millis_opt(time)
                    .single()
                    .map_or_else(
                        || "—".to_owned(),
                        |time| time.format("%Y-%m-%d %H:%M").to_string(),
                    );
                ScheduledInventoryRow {
                    schedule: schedule.clone(),
                    project,
                    time_label: if schedule.state == ScheduledInputState::Paused {
                        muxdock_ui::i18n::tr("The next send is set when you resume.").into()
                    } else {
                        format!("{} {time}", muxdock_ui::i18n::tr(prefix))
                    },
                    has_open_session: matches!(session_open, ScheduledSessionOpen::Focus(_)),
                    can_open_session: session_open != ScheduledSessionOpen::Unavailable,
                    can_retry_original: schedule.repeat.is_none()
                        && schedule.repeat_origin.is_none()
                        && self.scheduled_original_session(schedule).is_some(),
                    last_sent_label: schedule
                        .sent_at_ms
                        .and_then(|time| chrono::Local.timestamp_millis_opt(time).single())
                        .map(|time| time.format("%Y-%m-%d %H:%M").to_string()),
                    repeat_until_label: schedule
                        .repeat
                        .as_ref()
                        .and_then(|repeat| repeat.until_ms)
                        .and_then(|time| chrono::Local.timestamp_millis_opt(time).single())
                        .map(|time| time.format("%Y-%m-%d %H:%M").to_string()),
                    can_edit: schedule.is_editable()
                        && self.scheduled_original_session(schedule).is_some(),
                    live_share: Self::scheduled_token_is_live_share(&schedule.session_token),
                }
            })
            .collect();
        ScheduledInventoryView {
            rows,
            error: self.scheduled_input_project_error.clone(),
            resume_targets: self.scheduled_resume_targets(),
        }
    }

    pub(crate) fn scheduled_resume_targets(&self) -> Vec<ScheduledResumeTarget> {
        self.sessions
            .iter()
            .enumerate()
            .filter_map(|(session_idx, session)| {
                let session = session.as_ref()?;
                (Self::schedule_capable(session) && self.locate_terminal(session_idx).is_some())
                    .then(|| ScheduledResumeTarget {
                        session_idx,
                        session_token: Self::scheduled_session_token(session),
                        label: format!(
                            "{} · {}",
                            session.tool.display_name(),
                            self.scheduled_target_label(session)
                        ),
                    })
            })
            .collect()
    }

    pub(crate) fn open_scheduled_task_session(&mut self, id: &str) -> Task<Message> {
        let Some(window) = self.scheduled_input_list_window else {
            return Task::none();
        };
        let Some(schedule) = self
            .scheduled_inputs
            .iter()
            .find(|schedule| schedule.id == id)
            .cloned()
        else {
            return Task::none();
        };
        match self.scheduled_session_open_plan(&schedule) {
            ScheduledSessionOpen::Focus(index) => {
                self.scheduled_input_list_window = None;
                self.scheduled_input_project_error = None;
                self.focus_session(index)
            }
            ScheduledSessionOpen::Resume { id, agent, project } => {
                if self
                    .windows
                    .get(&window)
                    .is_none_or(|window| window.tree.focused().is_none())
                {
                    self.scheduled_input_project_error =
                        Some("Window is no longer available".into());
                    return Task::none();
                }
                self.focused_window = Some(window);
                let launch_project = project.as_project();
                let entry = muxdock_core::project_view::SessionEntry {
                    id,
                    tool: agent,
                    title: project.name,
                    started_at: std::time::UNIX_EPOCH,
                    updated_at: std::time::UNIX_EPOCH,
                    size_bytes: 0,
                };
                let Some(index) = self.launch_session(&entry, Some(&launch_project)) else {
                    self.scheduled_input_project_error = Some(
                        "Could not open this session. Check the directory and Agent installation."
                            .into(),
                    );
                    return Task::none();
                };
                self.scheduled_input_list_window = None;
                self.scheduled_input_project_error = None;
                self.rebuild_agent_dock_entries();
                Task::batch([
                    self.focus_session(index),
                    self.kick_dock_stats(&crate::dock_target_from_project(Some(&launch_project))),
                ])
            }
            ScheduledSessionOpen::Unavailable => {
                self.scheduled_input_project_error =
                    Some("This task did not record its session/project context.".into());
                Task::none()
            }
        }
    }

    pub(crate) fn open_scheduled_project(&mut self, id: &str, agent: &AgentTool) -> Task<Message> {
        let Some(window) = self.scheduled_input_list_window else {
            return Task::none();
        };
        let Some(project) = self
            .scheduled_inputs
            .iter()
            .find(|schedule| schedule.id == id)
            .and_then(|schedule| self.scheduled_effective_project(schedule))
        else {
            self.scheduled_input_project_error =
                Some("This task did not record its session/project context.".into());
            return Task::none();
        };
        self.ensure_scheduled_project_open(window, &project, agent)
    }

    fn ensure_scheduled_project_open(
        &mut self,
        window: window::Id,
        project: &ScheduledProject,
        agent: &AgentTool,
    ) -> Task<Message> {
        if project.path.trim().is_empty() {
            self.scheduled_input_project_error =
                Some("This task did not record its session/project context.".into());
            return Task::none();
        }
        if let Some(index) = self.scheduled_existing_project_session(project, agent) {
            self.scheduled_input_list_window = None;
            return self.focus_session(index);
        }
        if self
            .windows
            .get(&window)
            .is_none_or(|window| window.tree.focused().is_none())
        {
            self.scheduled_input_project_error = Some("Window is no longer available".into());
            return Task::none();
        }
        self.focused_window = Some(window);
        let launch_project = project.as_project();
        let Some(index) = self.launch_new_session(agent, Some(&launch_project), None) else {
            self.scheduled_input_project_error = Some(
                "Could not open this project. Check the directory and Agent installation.".into(),
            );
            return Task::none();
        };
        if let Some(project_id) = &project.project_id {
            self.last_agent.insert(project_id.clone(), agent.clone());
        }
        self.pending_recent.insert(
            index,
            PendingRecent {
                project_id: project.project_id.clone(),
                project_name: project.name.clone(),
                agent: agent.clone(),
            },
        );
        self.scheduled_input_list_window = None;
        self.scheduled_input_project_error = None;
        self.rebuild_agent_dock_entries();
        Task::batch([
            self.focus_session(index),
            self.kick_dock_stats(&crate::dock_target_from_project(Some(&launch_project))),
        ])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use muxdock_core::{
        agent::AgentAdapter,
        vt::{ScreenBuffer, ScreenSize},
    };
    use muxdock_platform::{Pty, PtyError, PtySize};
    use std::{
        io,
        sync::{Arc, Mutex, atomic::AtomicBool},
        time::SystemTime,
    };

    struct InertPty;
    impl Pty for InertPty {
        fn resize(&mut self, _: PtySize) -> Result<(), PtyError> {
            Ok(())
        }
        fn writer(&self) -> Box<dyn io::Write + Send> {
            Box::new(io::sink())
        }
        fn reader(&self) -> Box<dyn io::Read + Send> {
            Box::new(io::empty())
        }
        fn kill(&mut self) -> Result<(), PtyError> {
            Ok(())
        }
        fn try_wait(&mut self) -> Result<bool, PtyError> {
            Ok(false)
        }
        fn exit_code(&mut self) -> Option<i32> {
            None
        }
        fn process_id(&self) -> Option<u32> {
            None
        }
        fn arm_exit_watcher(
            &mut self,
            _: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<(), PtyError> {
            Ok(())
        }
    }

    fn ssh_project(host: &str, path: &str) -> Project {
        Project {
            name: "install".into(),
            path: path.into(),
            target: ProjectTarget::Ssh {
                host: host.into(),
                user: "carol".into(),
                port: Some(2222),
            },
        }
    }

    fn terminal(project: &Project, agent: AgentTool) -> session::TerminalSession {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        })));
        session::TerminalSession {
            terminal_runtime: session::TerminalRuntime::new(Arc::clone(&screen)),
            screen,
            writer: Arc::new(Mutex::new(Box::new(io::sink()))),
            profile_id: String::new(),
            profile_name: project.name.clone(),
            tool: muxdock_core::tool::ToolKind::from(agent.clone()),
            cwd: project.path.clone(),
            program: "fixture".into(),
            adapter: Arc::new(Mutex::new(AgentAdapter::Shell)),
            pty: Some(Box::new(InertPty)),
            exited: Arc::new(AtomicBool::new(false)),
            exit_watch_armed: true,
            session_entry_id: None,
            dock_target: crate::dock_target_from_project(Some(project)),
            started_at: SystemTime::UNIX_EPOCH,
            activity: Arc::new(session::SessionActivity::default()),
            exit_state: None,
            relaunch: Some(muxdock_platform::RelaunchInfo {
                tool: agent,
                project: Some(project.clone()),
                resume_id: None,
                additions: None,
            }),
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: None,
        }
    }

    fn app_with_session(project: &Project, agent: AgentTool) -> MuxDockApp {
        let mut app = MuxDockApp::new_inner();
        app.scheduled_inputs.clear();
        app.resolved_projects = vec![muxdock_core::project_catalog::ResolvedProject {
            id: "configured-id".into(),
            project: project.clone(),
        }];
        app.sessions.push(Some(terminal(project, agent)));
        let window = app.active_window_id().unwrap();
        let win = app.windows.get_mut(&window).unwrap();
        win.tree
            .insert_tab(win.tree.root(), 0, session::term_view(0))
            .unwrap();
        app
    }

    fn schedule(app: &MuxDockApp) -> ScheduledInput {
        ScheduledInput::new(
            "row".into(),
            0,
            MuxDockApp::scheduled_session_token(app.sessions[0].as_ref().unwrap()),
            MuxDockApp::scheduled_tool_wire(app.sessions[0].as_ref().unwrap().tool).into(),
            "install · carol@nova".into(),
            "hello".into(),
            true,
            true,
            2_000,
            1_000,
        )
    }

    /// A session that cannot take scheduled input names why. The session menu
    /// shows that reason on its disabled row instead of an action that only
    /// flashed "this session cannot receive scheduled input" (2026-11-28).
    #[test]
    fn unschedulable_sessions_name_the_reason_in_both_languages() {
        use muxdock_core::settings::UiLanguage;
        use muxdock_ui::i18n::translate;
        let project = ssh_project("nova", "/git/install");
        let mut terminal = terminal(&project, AgentTool::ClaudeCode);
        assert_eq!(MuxDockApp::schedule_unavailable_reason(&terminal), None);
        assert!(MuxDockApp::schedule_capable(&terminal));

        terminal
            .exited
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let exited = MuxDockApp::schedule_unavailable_reason(&terminal).unwrap();
        assert!(!MuxDockApp::schedule_capable(&terminal));

        terminal
            .exited
            .store(false, std::sync::atomic::Ordering::SeqCst);
        terminal.tool = muxdock_core::tool::ToolKind::Shell;
        let shell = MuxDockApp::schedule_unavailable_reason(&terminal).unwrap();

        terminal.tool = muxdock_core::tool::ToolKind::Codex;
        terminal.pty = None;
        let no_pty = MuxDockApp::schedule_unavailable_reason(&terminal).unwrap();

        // A joined Live Share has no local PTY but takes scheduled input
        // until the relay ends (ADR-0245).
        let join = crate::live_share::JoinShareController::detached_for_test();
        terminal.join_share = Some(join.clone());
        assert_eq!(MuxDockApp::schedule_unavailable_reason(&terminal), None);
        join.set_phase_for_test(crate::live_share::JoinSharePhase::Reconnecting {
            attempt: 1,
            reason: "network changed".into(),
        });
        assert_eq!(MuxDockApp::schedule_unavailable_reason(&terminal), None);
        join.set_phase_for_test(crate::live_share::JoinSharePhase::Ended("host left".into()));
        let ended = MuxDockApp::schedule_unavailable_reason(&terminal).unwrap();

        let reasons = [exited, shell, no_pty, ended];
        for (i, reason) in reasons.iter().enumerate() {
            assert!(!reasons[..i].contains(reason), "{reason}");
            let zh = translate(UiLanguage::SimplifiedChinese, reason);
            assert_ne!(zh, *reason, "untranslated: {reason}");
            assert!(zh.contains("定时任务"), "{zh}");
        }
    }

    struct ViewerFixture {
        app: MuxDockApp,
        output: Arc<Mutex<Vec<u8>>>,
        join: crate::live_share::JoinShareController,
        _root: tempfile::TempDir,
    }

    /// A tab that joined a Live Share: no local PTY, a relay controller, and
    /// a writer that records what the relay would carry to the host.
    fn viewer_fixture() -> ViewerFixture {
        let project = ssh_project("inert-host", "/git/sparrow");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let root = tempfile::tempdir().unwrap();
        app.scheduled_input_store =
            muxdock_platform::FileScheduledInputStore::for_path(root.path().join("schedules.json"));
        let output = Arc::new(Mutex::new(Vec::new()));
        let join = crate::live_share::JoinShareController::detached_for_test();
        let session = app.sessions[0].as_mut().unwrap();
        session.pty = None;
        session.relaunch = None;
        session.dock_target = session::DockTarget::Unsupported;
        session.join_share = Some(join.clone());
        session.writer = Arc::new(Mutex::new(Box::new(ScheduledCaptureWriter {
            output: Arc::clone(&output),
            partial_failure: false,
            flush_failure: false,
        })));
        app.dock_polling
            .live_status
            .insert(0, muxdock_core::agent_dock::AgentStatus::Idle);
        ViewerFixture {
            app,
            output,
            join,
            _root: root,
        }
    }

    /// The user's sparrow case (2026-11-28): a laptop that joined the
    /// desktop's Live Share schedules input there. It survives the relay
    /// re-importing the host screen and waits out a reconnect.
    #[test]
    fn live_share_viewer_sends_scheduled_input_through_the_relay() {
        let mut fixture = viewer_fixture();
        let session = fixture.app.sessions[0].as_ref().unwrap();
        assert!(MuxDockApp::schedule_capable(session));
        assert_eq!(
            fixture.app.scheduled_target_label(session),
            "sparrow · Live Share"
        );
        // The host's path is not a local project: nothing may reopen it here.
        assert_eq!(fixture.app.scheduled_project_snapshot(0), None);

        let mut item = schedule(&fixture.app);
        // Even a plan that sends while busy holds off while reconnecting.
        item.wait_for_ready = false;
        fixture.app.scheduled_inputs.push(item.clone());

        // A reconnect imports the host snapshot into a new screen buffer.
        let session = fixture.app.sessions[0].as_ref().unwrap();
        *session.screen.lock().unwrap() = ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 });
        assert_eq!(
            MuxDockApp::scheduled_session_token(session),
            item.session_token
        );

        fixture
            .join
            .set_phase_for_test(crate::live_share::JoinSharePhase::Reconnecting {
                attempt: 1,
                reason: "network changed".into(),
            });
        tick_and_press(&mut fixture.app, 2_000);
        assert!(fixture.output.lock().unwrap().is_empty());
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::WaitingForAgent
        );

        fixture
            .join
            .set_phase_for_test(crate::live_share::JoinSharePhase::Active);
        tick_and_press(&mut fixture.app, 3_000);
        assert_eq!(&*fixture.output.lock().unwrap(), b"hello\r");
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Sent
        );
    }

    #[test]
    fn live_share_viewer_input_is_not_sent_after_a_long_reconnect_or_an_ended_share() {
        let mut fixture = viewer_fixture();
        fixture.app.scheduled_inputs.push(schedule(&fixture.app));
        fixture
            .join
            .set_phase_for_test(crate::live_share::JoinSharePhase::Reconnecting {
                attempt: 4,
                reason: "asleep".into(),
            });
        tick_and_press(&mut fixture.app, 2_000);
        tick_and_press(
            &mut fixture.app,
            2_000 + muxdock_core::scheduled_input::READY_GRACE_MS,
        );
        let item = &fixture.app.scheduled_inputs[0];
        assert_eq!(item.state, ScheduledInputState::NeedsAttention);
        assert_eq!(
            item.last_error.as_deref(),
            Some("Live Share did not reconnect in time")
        );

        let mut fixture = viewer_fixture();
        fixture.app.scheduled_inputs.push(schedule(&fixture.app));
        fixture
            .join
            .set_phase_for_test(crate::live_share::JoinSharePhase::Ended("host left".into()));
        tick_and_press(&mut fixture.app, 2_000);
        assert!(fixture.output.lock().unwrap().is_empty());
        let item = &fixture.app.scheduled_inputs[0];
        assert_eq!(item.state, ScheduledInputState::NeedsAttention);
        assert_eq!(
            item.last_error.as_deref(),
            Some("Session is no longer available")
        );
    }

    /// Reconnect on an ended Live Share tab (2026-11-28) used to open a second
    /// tab and leave the old one as "[Relay ended]". The rejoin now takes the
    /// old tab's place, and its scheduled input follows (ADR-0247).
    #[test]
    fn reconnecting_an_ended_live_share_tab_rejoins_in_its_place() {
        let mut fixture = viewer_fixture();
        let other = ssh_project("nova", "/git/install");
        fixture
            .app
            .sessions
            .push(Some(terminal(&other, AgentTool::ClaudeCode)));
        let window = fixture.app.active_window_id().unwrap();
        let leaf = fixture.app.windows.get(&window).unwrap().tree.root();
        fixture
            .app
            .windows
            .get_mut(&window)
            .unwrap()
            .tree
            .insert_tab(leaf, 1, session::term_view(1))
            .unwrap();
        let item = schedule(&fixture.app);
        fixture.app.scheduled_inputs.push(item.clone());
        fixture
            .join
            .set_phase_for_test(crate::live_share::JoinSharePhase::Ended(
                "disconnected".into(),
            ));
        fixture.app.live_share_join = Some(crate::LiveShareJoinDialog {
            window,
            invite: String::new(),
            connecting: true,
            connecting_recent: None,
            replace_session: Some(0),
            pending_invite: String::new(),
            recent: Vec::new(),
            error: None,
            request_id: 9,
            abort_handle: None,
            connect_started_at: None,
        });
        let joined = crate::live_share::JoinedLiveShare {
            title: "sparrow".into(),
            tool: "claude".into(),
            metadata: crate::live_share::LiveShareSessionMetadata::default(),
            terminal: session::TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(
                ScreenSize { cols: 80, rows: 24 },
            )))),
            writer: Arc::new(Mutex::new(Box::new(io::sink()))),
            // The same share (same session id), connected again.
            controller: crate::live_share::JoinShareController::detached_for_test(),
        };
        let _ = fixture.app.finish_live_share_join(9, Ok(joined));

        let (tabs, active) = fixture
            .app
            .windows
            .get(&window)
            .unwrap()
            .tree
            .tabs_of(leaf)
            .unwrap();
        let replacement = session::view_sidx(&tabs[0]);
        assert_ne!(replacement, 0);
        assert_eq!((tabs.len(), active), (2, 0), "in the old tab's place");
        assert_eq!(session::view_sidx(&tabs[1]), 1);
        assert!(
            fixture.app.sessions[0].is_none(),
            "no [Relay ended] tab left"
        );
        let moved = &fixture.app.scheduled_inputs[0];
        assert_eq!(moved.session_idx, replacement);
        assert_eq!(moved.session_token, item.session_token);
        assert_eq!(
            fixture.app.scheduled_original_session(moved),
            Some(replacement)
        );
    }

    /// A rejoin of a different share, or of one whose old tab recovered on
    /// its own, still opens a new tab and leaves the other tab alone.
    #[test]
    fn a_rejoin_that_does_not_match_the_ended_tab_opens_a_new_tab() {
        let mut fixture = viewer_fixture();
        // Still active: the relay came back before the manual rejoin finished.
        let window = fixture.app.active_window_id().unwrap();
        fixture.app.live_share_join = Some(crate::LiveShareJoinDialog {
            window,
            invite: String::new(),
            connecting: true,
            connecting_recent: None,
            replace_session: Some(0),
            pending_invite: String::new(),
            recent: Vec::new(),
            error: None,
            request_id: 3,
            abort_handle: None,
            connect_started_at: None,
        });
        let joined = crate::live_share::JoinedLiveShare {
            title: "sparrow".into(),
            tool: "claude".into(),
            metadata: crate::live_share::LiveShareSessionMetadata::default(),
            terminal: session::TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(
                ScreenSize { cols: 80, rows: 24 },
            )))),
            writer: Arc::new(Mutex::new(Box::new(io::sink()))),
            controller: crate::live_share::JoinShareController::detached_for_test(),
        };
        let _ = fixture.app.finish_live_share_join(3, Ok(joined));
        let leaf = fixture.app.windows.get(&window).unwrap().tree.root();
        let (tabs, _) = fixture
            .app
            .windows
            .get(&window)
            .unwrap()
            .tree
            .tabs_of(leaf)
            .unwrap();
        assert_eq!(tabs.len(), 2);
        assert_eq!(session::view_sidx(&tabs[0]), 0);
        assert!(fixture.app.sessions[0].is_some());
    }

    /// 2026-11-29: reopening 定时任务… showed a blank form, and a defined
    /// task could not be changed. Editing loads it, keeps its identity and,
    /// unless the time is touched, its exact send time (ADR-0251).
    #[test]
    fn a_defined_task_is_listed_loaded_and_saved_in_place() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let root = tempfile::tempdir().unwrap();
        app.scheduled_input_store =
            muxdock_platform::FileScheduledInputStore::for_path(root.path().join("schedules.json"));
        let due = crate::config::epoch_ms() + 3_600_000;
        let mut task = schedule(&app);
        task.due_at_ms = due;
        let id = task.id.clone();
        app.scheduled_inputs.push(task);

        drop(app.update(Message::ScheduledInputEdit(id.clone())));
        let dialog = app.scheduled_input_dialog.as_ref().unwrap();
        assert_eq!(dialog.editing.as_deref(), Some(id.as_str()));
        assert_eq!(dialog.editor.text().trim_end(), "hello");
        let existing = app.scheduled_dialog_existing(dialog);
        assert_eq!(existing.len(), 1);
        assert!(existing[0].editing);

        app.scheduled_input_dialog.as_mut().unwrap().editor =
            iced::widget::text_editor::Content::with_text("changed");
        drop(app.update(Message::ScheduledInputCreate));
        assert!(app.scheduled_input_dialog.is_none(), "saved and closed");
        assert_eq!(app.scheduled_inputs.len(), 1, "no second task");
        let saved = &app.scheduled_inputs[0];
        assert_eq!(
            (saved.id.as_str(), saved.text.trim_end()),
            (id.as_str(), "changed")
        );
        assert_eq!(saved.due_at_ms, due, "an untouched time is kept exactly");

        // Touching the time takes the form's time: 30 minutes from now.
        drop(app.update(Message::ScheduledInputEdit(id)));
        drop(app.update(Message::ScheduledInputTimeAction(
            muxdock_ui::scheduled_input::TimeAction::Mode(
                muxdock_ui::scheduled_input::TimeMode::Delay,
            ),
        )));
        let before = crate::config::epoch_ms();
        drop(app.update(Message::ScheduledInputCreate));
        let saved = &app.scheduled_inputs[0];
        assert!((before + 29 * 60_000..=before + 31 * 60_000).contains(&saved.due_at_ms));

        let inventory = app.scheduled_inventory_view();
        assert!(inventory.rows[0].can_edit);
        assert!(!inventory.rows[0].live_share);
    }

    #[test]
    fn live_share_tokens_are_recognised() {
        assert!(MuxDockApp::scheduled_token_is_live_share("42:7:live-AbC_d"));
        assert!(!MuxDockApp::scheduled_token_is_live_share("42:7:render-3"));
        assert!(!MuxDockApp::scheduled_token_is_live_share("42:7:3"));
    }

    #[test]
    fn scheduled_projects_snapshot_contains_catalog_name_path_and_full_ssh_target() {
        let project = ssh_project("nova", "/git/install");
        let app = app_with_session(&project, AgentTool::ClaudeCode);
        let info = app.scheduled_project_snapshot(0).unwrap();
        assert_eq!(info.project_id.as_deref(), Some("configured-id"));
        assert_eq!(info.path, "/git/install");
        assert_eq!(info.location_label(), "SSH · carol@nova:2222");
    }

    #[test]
    fn scheduled_projects_reuse_requires_same_location_agent_and_owned_live_session() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let info = ScheduledProject::from_project(None, &project);
        assert_eq!(
            app.scheduled_existing_project_session(&info, &AgentTool::ClaudeCode),
            Some(0)
        );
        assert_eq!(
            app.scheduled_existing_project_session(&info, &AgentTool::Codex),
            None
        );
        let other = ScheduledProject::from_project(None, &ssh_project("homebox", "/git/install"));
        assert_eq!(
            app.scheduled_existing_project_session(&other, &AgentTool::ClaudeCode),
            None
        );
        app.sessions[0].as_mut().unwrap().pty = None;
        assert_eq!(
            app.scheduled_existing_project_session(&info, &AgentTool::ClaudeCode),
            None
        );
    }

    #[test]
    fn scheduled_projects_closed_legacy_record_does_not_guess_from_same_name_catalog_entry() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let row = schedule(&app);
        app.sessions[0] = None;
        assert!(app.scheduled_effective_project(&row).is_none());
    }

    #[test]
    fn scheduled_projects_reopened_slot_is_not_the_original_delivery_target() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.project = app.scheduled_project_snapshot(0);
        row.session_id = Some("original-session".into());
        let original_token = row.session_token.clone();
        app.scheduled_inputs.push(row);
        app.sessions[0] = Some(terminal(&project, AgentTool::ClaudeCode));
        app.sessions[0].as_mut().unwrap().session_entry_id = Some("original-session".into());
        let inventory = app.scheduled_inventory_view();
        assert!(inventory.rows[0].has_open_session);
        assert!(!inventory.rows[0].can_retry_original);
        assert_eq!(inventory.rows[0].schedule.session_token, original_token);
        assert_ne!(
            MuxDockApp::scheduled_session_token(app.sessions[0].as_ref().unwrap()),
            original_token
        );
    }

    #[test]
    fn scheduled_projects_sent_row_shows_sent_time_and_context_after_session_close() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.project = app.scheduled_project_snapshot(0);
        row.state = ScheduledInputState::Sent;
        row.sent_at_ms = Some(3_000);
        app.scheduled_inputs.push(row);
        app.sessions[0] = None;
        let inventory = app.scheduled_inventory_view();
        assert_eq!(
            inventory.rows[0].project.as_ref().unwrap().path,
            "/git/install"
        );
        assert!(!inventory.rows[0].has_open_session);
        assert!(
            inventory.rows[0]
                .time_label
                .starts_with(muxdock_ui::i18n::tr("Sent at"))
        );
        assert!(!inventory.rows[0].time_label.contains("Due now"));
    }

    #[test]
    fn scheduled_projects_terminal_reset_does_not_change_delivery_identity() {
        let project = ssh_project("nova", "/git/install");
        let app = app_with_session(&project, AgentTool::ClaudeCode);
        let session = app.sessions[0].as_ref().unwrap();
        let before = MuxDockApp::scheduled_session_token(session);
        session.terminal_runtime.feed_output(b"\x1bc");
        assert_eq!(MuxDockApp::scheduled_session_token(session), before);
    }

    #[test]
    fn scheduled_projects_keep_task_location_after_close_and_catalog_changes() {
        let original = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&original, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.project = app.scheduled_project_snapshot(0);
        app.resolved_projects[0].project.path = "/git/moved-install".into();
        assert_eq!(
            app.scheduled_effective_project(&row).unwrap().path,
            "/git/install"
        );
        app.sessions[0] = None;
        assert_eq!(
            app.scheduled_effective_project(&row).unwrap().path,
            "/git/install"
        );
    }

    #[test]
    fn scheduled_session_open_resumes_recorded_id_project_and_tool_for_all_agents() {
        let project = ssh_project("nova", "/git/install");
        for agent in [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
            let mut app = app_with_session(&project, agent.clone());
            let mut row = schedule(&app);
            row.project = app.scheduled_project_snapshot(0);
            row.session_id = Some("ses_original-123".into());
            app.sessions[0] = Some(terminal(&project, agent.clone()));
            app.sessions[0].as_mut().unwrap().session_entry_id = Some("different-session".into());
            assert_eq!(
                app.scheduled_session_open_plan(&row),
                ScheduledSessionOpen::Resume {
                    id: "ses_original-123".into(),
                    agent,
                    project: row.project.clone().unwrap(),
                }
            );
            app.sessions[0] = None;
            assert!(matches!(
                app.scheduled_session_open_plan(&row),
                ScheduledSessionOpen::Resume { .. }
            ));
        }
    }

    #[test]
    fn scheduled_session_open_focus_requires_exact_id_project_target_and_tool() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.project = app.scheduled_project_snapshot(0);
        row.session_id = Some("saved-session".into());
        for (candidate, agent, id, expected_focus) in [
            (
                project.clone(),
                AgentTool::ClaudeCode,
                "saved-session",
                true,
            ),
            (
                project.clone(),
                AgentTool::ClaudeCode,
                "other-session",
                false,
            ),
            (project, AgentTool::Codex, "saved-session", false),
            (
                ssh_project("homebox", "/git/install"),
                AgentTool::ClaudeCode,
                "saved-session",
                false,
            ),
            (
                ssh_project("nova", "/other/install"),
                AgentTool::ClaudeCode,
                "saved-session",
                false,
            ),
        ] {
            app.sessions[0] = Some(terminal(&candidate, agent));
            app.sessions[0].as_mut().unwrap().session_entry_id = Some(id.into());
            assert_eq!(
                matches!(
                    app.scheduled_session_open_plan(&row),
                    ScheduledSessionOpen::Focus(0)
                ),
                expected_focus
            );
        }
    }

    #[test]
    fn scheduled_session_open_cannot_guess_a_closed_legacy_session() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let row = schedule(&app);
        assert_eq!(
            app.scheduled_session_open_plan(&row),
            ScheduledSessionOpen::Focus(0)
        );
        app.sessions[0] = Some(terminal(&project, AgentTool::ClaudeCode));
        assert_eq!(
            app.scheduled_session_open_plan(&row),
            ScheduledSessionOpen::Unavailable
        );
        let mut row = row;
        row.project = app.scheduled_project_snapshot(0);
        app.scheduled_inputs.push(row);
        let inventory = app.scheduled_inventory_view();
        assert!(inventory.rows[0].project.is_some());
        assert!(!inventory.rows[0].can_open_session);
        assert!(!inventory.rows[0].has_open_session);
    }

    #[test]
    fn scheduled_session_context_captures_late_id_but_freezes_sent_conversation() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.state = ScheduledInputState::Sent;
        app.scheduled_inputs.push(row);
        app.sessions[0].as_mut().unwrap().session_entry_id = Some("first-session".into());
        let update = app.scheduled_context_updates().pop().unwrap();
        assert_eq!(update.session_id.as_deref(), Some("first-session"));
        assert_eq!(update.project.unwrap().path, "/git/install");
        app.scheduled_inputs[0].project = app.scheduled_project_snapshot(0);
        app.scheduled_inputs[0].session_id = Some("first-session".into());
        app.dock_polling
            .remote_session_ids
            .insert(0, "after-clear".into());
        assert!(app.scheduled_context_updates().is_empty());
        assert!(
            matches!(app.scheduled_session_open_plan(&app.scheduled_inputs[0]), ScheduledSessionOpen::Resume { id, .. } if id == "first-session")
        );
        app.scheduled_inputs[0].state = ScheduledInputState::Scheduled;
        assert_eq!(
            app.scheduled_context_updates()
                .pop()
                .unwrap()
                .session_id
                .as_deref(),
            Some("after-clear")
        );
    }

    #[test]
    fn scheduled_session_context_ignores_reused_slots_and_retains_exited_source_id() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        app.scheduled_inputs.push(schedule(&app));
        app.sessions[0].as_mut().unwrap().session_entry_id = Some("source-session".into());
        app.sessions[0]
            .as_ref()
            .unwrap()
            .exited
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            app.scheduled_context_updates()
                .pop()
                .unwrap()
                .session_id
                .as_deref(),
            Some("source-session")
        );
        app.sessions[0] = Some(terminal(&project, AgentTool::ClaudeCode));
        app.sessions[0].as_mut().unwrap().session_entry_id = Some("other-session".into());
        assert!(app.scheduled_context_updates().is_empty());
    }

    #[test]
    fn scheduled_session_invalid_resume_ids_cannot_launch() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::ClaudeCode);
        let mut row = schedule(&app);
        row.project = app.scheduled_project_snapshot(0);
        app.sessions[0] = None;
        for id in [
            "",
            "--latest",
            "../../thread",
            "thread;echo hi",
            "thread\nother",
        ] {
            row.session_id = Some(id.into());
            assert_eq!(
                app.scheduled_session_open_plan(&row),
                ScheduledSessionOpen::Unavailable
            );
        }
    }

    #[test]
    fn scheduled_session_codex_rebind_does_not_capture_stale_launch_id() {
        let project = ssh_project("nova", "/git/install");
        let mut app = app_with_session(&project, AgentTool::Codex);
        app.sessions[0].as_mut().unwrap().session_entry_id = Some("old-thread".into());
        let mut binding =
            crate::CodexBinding::new(SystemTime::UNIX_EPOCH, std::collections::BTreeSet::new());
        binding.lock_to("old-thread");
        app.dock_polling.codex_bindings.insert(0, binding);
        assert_eq!(
            app.scheduled_native_session_id(0).as_deref(),
            Some("old-thread")
        );
        app.dock_polling
            .codex_bindings
            .get_mut(&0)
            .unwrap()
            .note_new_chat_submitted(SystemTime::now());
        assert_eq!(app.scheduled_native_session_id(0), None);
        app.dock_polling
            .codex_bindings
            .get_mut(&0)
            .unwrap()
            .lock_to("new-thread");
        assert_eq!(
            app.scheduled_native_session_id(0).as_deref(),
            Some("new-thread")
        );
    }

    struct ScheduledCaptureWriter {
        output: Arc<Mutex<Vec<u8>>>,
        partial_failure: bool,
        flush_failure: bool,
    }

    impl io::Write for ScheduledCaptureWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut output = self.output.lock().unwrap();
            if self.partial_failure && !output.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "fixture partial write",
                ));
            }
            let count = if self.partial_failure {
                bytes.len().min(2)
            } else {
                bytes.len()
            };
            output.extend_from_slice(&bytes[..count]);
            drop(output);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.flush_failure {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "fixture flush"))
            } else {
                Ok(())
            }
        }
    }

    struct RepeatFixture {
        app: MuxDockApp,
        output: Arc<Mutex<Vec<u8>>>,
        root: tempfile::TempDir,
    }

    fn repeat_fixture(agent: AgentTool) -> RepeatFixture {
        let project = ssh_project("inert-host", "/git/app");
        let mut app = app_with_session(&project, agent);
        let root = tempfile::tempdir().unwrap();
        app.scheduled_input_store =
            muxdock_platform::FileScheduledInputStore::for_path(root.path().join("schedules.json"));
        let output = Arc::new(Mutex::new(Vec::new()));
        app.sessions[0].as_mut().unwrap().writer =
            Arc::new(Mutex::new(Box::new(ScheduledCaptureWriter {
                output: Arc::clone(&output),
                partial_failure: false,
                flush_failure: false,
            })));
        let mut plan = schedule(&app);
        plan.project = app.scheduled_project_snapshot(0);
        plan.set_repeat(3 * 3_600_000).unwrap();
        app.scheduled_inputs.push(plan);
        app.dock_polling
            .live_status
            .insert(0, muxdock_core::agent_dock::AgentStatus::Idle);
        RepeatFixture { app, output, root }
    }

    #[test]
    fn scheduled_repeat_sends_once_per_slot_for_all_agents_and_keeps_history_separate() {
        for agent in [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
            let mut fixture = repeat_fixture(agent);
            tick_and_press(&mut fixture.app, 2_000);
            assert_eq!(&*fixture.output.lock().unwrap(), b"hello\r");
            assert_eq!(fixture.app.scheduled_inputs.len(), 2);
            let plan = &fixture.app.scheduled_inputs[0];
            assert_eq!(plan.state, ScheduledInputState::Scheduled);
            assert_eq!(plan.due_at_ms, 10_802_000);
            assert_eq!(plan.repeat.as_ref().unwrap().sent_count, 1);
            let history = &fixture.app.scheduled_inputs[1];
            assert_eq!(history.state, ScheduledInputState::Sent);
            assert_eq!(history.repeat_origin.as_deref(), Some("row"));
            assert_eq!(fixture.app.scheduled_input_store.load().len(), 2);
            tick_and_press(&mut fixture.app, 2_000);
            tick_and_press(&mut fixture.app, 100_000);
            assert_eq!(&*fixture.output.lock().unwrap(), b"hello\r");
            tick_and_press(&mut fixture.app, 10_802_000);
            assert_eq!(&*fixture.output.lock().unwrap(), b"hello\rhello\r");
            assert_eq!(
                fixture.app.scheduled_inputs[0]
                    .repeat
                    .as_ref()
                    .unwrap()
                    .sent_count,
                2
            );
            fixture.app.clear_finished_scheduled_inputs();
            assert_eq!(fixture.app.scheduled_inputs.len(), 1);
            assert_eq!(
                fixture.app.scheduled_inputs[0].state,
                ScheduledInputState::Scheduled
            );
        }
    }

    #[test]
    fn scheduled_repeat_insert_only_does_not_append_enter() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        fixture.app.scheduled_inputs[0].submit = false;
        tick_and_press(&mut fixture.app, 2_000);
        assert_eq!(&*fixture.output.lock().unwrap(), b"hello");
    }

    #[test]
    fn scheduled_repeat_busy_timeout_skips_round_and_closed_session_pauses_before_due() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        fixture
            .app
            .dock_polling
            .live_status
            .insert(0, muxdock_core::agent_dock::AgentStatus::Running);
        tick_and_press(&mut fixture.app, 2_000);
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::WaitingForAgent
        );
        tick_and_press(
            &mut fixture.app,
            2_000 + muxdock_core::scheduled_input::READY_GRACE_MS,
        );
        assert!(fixture.output.lock().unwrap().is_empty());
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Scheduled
        );
        assert_eq!(
            fixture.app.scheduled_inputs[1].state,
            ScheduledInputState::Skipped
        );
        assert_eq!(
            fixture.app.scheduled_inputs[0]
                .repeat
                .as_ref()
                .unwrap()
                .skipped_count,
            1
        );
        fixture.app.sessions[0]
            .as_mut()
            .unwrap()
            .exited
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tick_and_press(
            &mut fixture.app,
            2_000 + muxdock_core::scheduled_input::READY_GRACE_MS + 1,
        );
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
        fixture.app.clear_finished_scheduled_inputs();
        assert_eq!(fixture.app.scheduled_inputs.len(), 1);
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
    }

    #[test]
    fn scheduled_repeat_write_and_flush_failures_pause_without_automatic_retry() {
        for partial_failure in [true, false] {
            let mut fixture = repeat_fixture(AgentTool::Codex);
            fixture.app.sessions[0].as_mut().unwrap().writer =
                Arc::new(Mutex::new(Box::new(ScheduledCaptureWriter {
                    output: Arc::clone(&fixture.output),
                    partial_failure,
                    flush_failure: !partial_failure,
                })));
            tick_and_press(&mut fixture.app, 2_000);
            let written = fixture.output.lock().unwrap().clone();
            assert_eq!(
                fixture.app.scheduled_inputs[0].state,
                ScheduledInputState::Paused
            );
            assert_eq!(
                fixture.app.scheduled_inputs[0]
                    .repeat
                    .as_ref()
                    .unwrap()
                    .sent_count,
                0
            );
            assert_eq!(
                fixture.app.scheduled_inputs[1].state,
                ScheduledInputState::NeedsAttention
            );
            let row = fixture.app.scheduled_inputs[1].id.clone();
            drop(fixture.app.update(crate::Message::ScheduledInputRetry(row)));
            tick_and_press(&mut fixture.app, 99_999_999);
            assert_eq!(*fixture.output.lock().unwrap(), written);
            assert_eq!(
                fixture.app.scheduled_inputs[1].state,
                ScheduledInputState::NeedsAttention
            );
            assert_eq!(
                fixture.app.scheduled_input_store.load()[0].state,
                ScheduledInputState::Paused
            );
        }
    }

    #[test]
    fn scheduled_repeat_storage_failure_prevents_any_write() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        fixture.app.scheduled_input_store = muxdock_platform::FileScheduledInputStore::for_path(
            fixture.root.path().join("missing-parent/tasks.json"),
        );
        tick_and_press(&mut fixture.app, 2_000);
        assert!(fixture.output.lock().unwrap().is_empty());
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
        tick_and_press(&mut fixture.app, 99_999);
        assert!(fixture.output.lock().unwrap().is_empty());
    }

    #[test]
    fn scheduled_repeat_resume_requires_current_owned_token_and_freezes_old_history() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        tick_and_press(&mut fixture.app, 2_000);
        let history = fixture.app.scheduled_inputs[1].clone();
        fixture.app.pause_scheduled_repeat("row");
        let project = ssh_project("other-inert-host", "/git/other");
        fixture
            .app
            .sessions
            .push(Some(terminal(&project, AgentTool::ClaudeCode)));
        let window = fixture.app.active_window_id().unwrap();
        let win = fixture.app.windows.get_mut(&window).unwrap();
        win.tree
            .insert_tab(win.tree.root(), 1, session::term_view(1))
            .unwrap();
        let target = fixture
            .app
            .scheduled_resume_targets()
            .into_iter()
            .find(|target| target.session_idx == 1)
            .unwrap();
        fixture.app.sessions[1] = Some(terminal(&project, AgentTool::ClaudeCode));
        fixture.app.resume_scheduled_repeat("row", &target);
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
        let target = fixture
            .app
            .scheduled_resume_targets()
            .into_iter()
            .find(|target| target.session_idx == 1)
            .unwrap();
        fixture.app.resume_scheduled_repeat("row", &target);
        let plan = &fixture.app.scheduled_inputs[0];
        assert_eq!(plan.state, ScheduledInputState::Scheduled);
        assert_eq!(plan.session_idx, 1);
        assert_eq!(plan.session_token, target.session_token);
        assert_eq!(plan.tool, "claude");
        assert!(plan.due_at_ms > crate::config::epoch_ms());
        assert_eq!(fixture.app.scheduled_original_session(plan), Some(1));
        assert_eq!(fixture.app.scheduled_inputs[1], history);
        assert_eq!(&*fixture.output.lock().unwrap(), b"hello\r");
        fixture.app.pause_scheduled_repeat("row");
        fixture.app.sessions[1].as_mut().unwrap().tool = muxdock_core::tool::ToolKind::Shell;
        assert!(
            fixture
                .app
                .scheduled_resume_targets()
                .iter()
                .all(|target| target.session_idx != 1)
        );
        fixture.app.resume_scheduled_repeat("row", &target);
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
    }

    #[test]
    fn scheduled_repeat_restart_retains_plan_and_never_delivers_stored_intent() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        fixture.app.scheduled_inputs[0].state = ScheduledInputState::Sending;
        fixture
            .app
            .scheduled_input_store
            .try_replace(&fixture.app.scheduled_inputs)
            .unwrap();
        let mut restored = fixture.app.scheduled_input_store.load();
        assert!(muxdock_core::scheduled_input::pause_restored_repeats(
            &mut restored
        ));
        fixture.app.scheduled_inputs = restored;
        tick_and_press(&mut fixture.app, 2_000);
        assert!(fixture.output.lock().unwrap().is_empty());
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Paused
        );
        fixture.app.cancel_scheduled_input("row");
        assert_eq!(
            fixture.app.scheduled_inputs[0].state,
            ScheduledInputState::Cancelled
        );
        fixture.app.clear_finished_scheduled_inputs();
        assert!(fixture.app.scheduled_inputs.is_empty());
    }

    #[test]
    fn scheduled_dialog_pins_original_transport_for_one_shot_and_repeat_creation() {
        for frequency in [
            muxdock_ui::scheduled_input::ScheduleFrequency::Once,
            muxdock_ui::scheduled_input::ScheduleFrequency::Repeat,
        ] {
            let mut fixture = repeat_fixture(AgentTool::Codex);
            fixture.app.scheduled_inputs.clear();
            let window = fixture.app.active_window_id().unwrap();
            drop(fixture.app.open_scheduled_input(window, 0));
            fixture
                .app
                .scheduled_input_dialog
                .as_mut()
                .unwrap()
                .time
                .apply(
                    muxdock_ui::scheduled_input::TimeAction::Frequency(frequency),
                    chrono::Local::now().date_naive(),
                );
            let old_token = fixture
                .app
                .scheduled_input_dialog
                .as_ref()
                .unwrap()
                .session_token
                .clone();
            let project = ssh_project("new-inert-host", "/git/new-target");
            fixture.app.sessions[0] = Some(terminal(&project, AgentTool::Codex));
            assert_ne!(
                MuxDockApp::scheduled_session_token(fixture.app.sessions[0].as_ref().unwrap()),
                old_token
            );
            drop(fixture.app.create_scheduled_input());
            assert!(fixture.app.scheduled_inputs.is_empty());
            assert!(
                fixture
                    .app
                    .scheduled_input_dialog
                    .as_ref()
                    .unwrap()
                    .error
                    .is_some()
            );
            assert!(fixture.output.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn scheduled_repeat_creation_uses_checked_store_and_immediate_first_slot() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        fixture.app.scheduled_inputs.clear();
        let window = fixture.app.active_window_id().unwrap();
        drop(fixture.app.open_scheduled_input(window, 0));
        let dialog = fixture.app.scheduled_input_dialog.as_mut().unwrap();
        dialog.time.apply(
            muxdock_ui::scheduled_input::TimeAction::Frequency(
                muxdock_ui::scheduled_input::ScheduleFrequency::Repeat,
            ),
            chrono::Local::now().date_naive(),
        );
        dialog.time.apply(
            muxdock_ui::scheduled_input::TimeAction::RepeatImmediately(true),
            chrono::Local::now().date_naive(),
        );
        let before = crate::config::epoch_ms();
        drop(fixture.app.create_scheduled_input());
        assert!(fixture.app.scheduled_input_dialog.is_none());
        assert_eq!(fixture.app.scheduled_inputs.len(), 1);
        let plan = &fixture.app.scheduled_inputs[0];
        assert_eq!(plan.repeat.as_ref().unwrap().interval_ms, 3 * 3_600_000);
        assert!(plan.due_at_ms >= before && plan.due_at_ms <= crate::config::epoch_ms());
        assert_eq!(fixture.app.scheduled_input_store.load()[0], *plan);
        tick_and_press(&mut fixture.app, crate::config::epoch_ms());
        assert_eq!(&*fixture.output.lock().unwrap(), b"continue\r");
        assert_eq!(
            fixture.app.scheduled_inputs[0]
                .repeat
                .as_ref()
                .unwrap()
                .sent_count,
            1
        );
    }

    #[test]
    fn scheduled_readiness_polling_survives_hidden_dock_and_stops_for_paused_plans() {
        let mut fixture = repeat_fixture(AgentTool::Codex);
        for window in fixture.app.windows.values_mut() {
            window.active_side_panel = None;
        }
        assert_eq!(
            fixture
                .app
                .scheduled_readiness_targets()
                .into_iter()
                .collect::<Vec<_>>(),
            [0]
        );
        let mut history = fixture.app.scheduled_inputs[0].clone();
        history.id = "past".into();
        history.repeat = None;
        history.repeat_origin = Some("row".into());
        fixture.app.scheduled_inputs.push(history);
        fixture.app.pause_scheduled_repeat("row");
        assert!(fixture.app.scheduled_readiness_targets().is_empty());
        fixture.app.scheduled_inputs[0].state = ScheduledInputState::Scheduled;
        fixture.app.scheduled_inputs[0].wait_for_ready = false;
        assert!(fixture.app.scheduled_readiness_targets().is_empty());
        fixture.app.scheduled_inputs[0].wait_for_ready = true;
        fixture.app.sessions[0]
            .as_mut()
            .unwrap()
            .exited
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.app.scheduled_readiness_targets().is_empty());
    }

    #[test]
    fn scheduled_repeat_preserves_bracketed_paste_and_encodes_enter_in_win32_mode() {
        use muxdock_core::vt::parser::VtSink;
        for win32 in [false, true] {
            let mut fixture = repeat_fixture(AgentTool::Codex);
            {
                let mut screen = fixture.app.sessions[0]
                    .as_ref()
                    .unwrap()
                    .screen
                    .lock()
                    .unwrap();
                screen.csi_dispatch(b'h', &[2004], b"?");
                if win32 {
                    screen.csi_dispatch(b'h', &[9001], b"?");
                }
            }
            tick_and_press(&mut fixture.app, 2_000);
            let bytes = fixture.output.lock().unwrap().clone();
            if win32 {
                assert!(bytes.ends_with(b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_"));
                assert!(!bytes.ends_with(b"\r"));
            } else {
                assert_eq!(bytes, b"\x1b[200~hello\x1b[201~\r");
            }
            assert_eq!(
                fixture.app.scheduled_inputs[0]
                    .repeat
                    .as_ref()
                    .unwrap()
                    .sent_count,
                1
            );
        }
    }

    #[test]
    fn session_connect_presses_enter_as_its_own_write_unless_a_person_typed() {
        use muxdock_core::vt::parser::VtSink;
        const WIN32_ENTER: &[u8] = b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_";
        for win32 in [false, true] {
            let mut fixture = repeat_fixture(AgentTool::ClaudeCode);
            {
                let mut screen = fixture.app.sessions[0]
                    .as_ref()
                    .unwrap()
                    .screen
                    .lock()
                    .unwrap();
                screen.csi_dispatch(b'h', &[2004], b"?");
                if win32 {
                    screen.csi_dispatch(b'h', &[9001], b"?");
                }
            }
            fixture
                .app
                .write_agent_text(0, "line one\nline two")
                .unwrap();
            let typed = fixture.output.lock().unwrap().clone();
            if win32 {
                // The fixture is an SSH session: `ssh.exe` owns mode 9001, so
                // the remote Agent gets a bracketed paste sent as key records.
                assert_eq!(
                    typed,
                    muxdock_core::vt::paste::forwarded_bracketed_paste_bytes(
                        "line one\nline two",
                        true
                    )
                );
            } else {
                assert_eq!(typed, b"\x1b[200~line one\nline two\x1b[201~");
            }

            fixture.app.press_agent_enter(0, 1);
            let submitted = fixture.output.lock().unwrap().clone();
            let enter: &[u8] = if win32 { WIN32_ENTER } else { b"\r" };
            assert_eq!(&submitted[typed.len()..], enter);

            // A person typed after the item: no Enter, their text stays theirs.
            fixture.app.sessions[0]
                .as_ref()
                .unwrap()
                .activity
                .note_human_input();
            fixture.app.press_agent_enter(0, 1);
            assert_eq!(fixture.output.lock().unwrap().len(), submitted.len());
        }
    }

    /// One scheduler tick, then the Enters it scheduled, pressed at once.
    fn tick_and_press(app: &mut MuxDockApp, now_ms: i64) {
        app.maintain_scheduled_inputs_at(now_ms);
        for enter in std::mem::take(&mut app.delayed_agent_enters) {
            app.press_agent_enter(enter.idx, enter.written_ms);
        }
    }

    #[test]
    fn scheduled_text_presses_enter_as_its_own_write() {
        let mut fixture = repeat_fixture(AgentTool::ClaudeCode);
        fixture.app.maintain_scheduled_inputs_at(2_000);
        assert_eq!(&*fixture.output.lock().unwrap(), b"hello");
        let enters = std::mem::take(&mut fixture.app.delayed_agent_enters);
        assert_eq!(enters.len(), 1);
        assert_eq!(enters[0].idx, 0);
        assert_eq!(
            enters[0].delay,
            crate::scheduled_input_runtime::submit_delay("hello")
        );
        fixture
            .app
            .press_agent_enter(enters[0].idx, enters[0].written_ms);
        assert_eq!(&*fixture.output.lock().unwrap(), b"hello\r");
    }

    #[test]
    fn enter_waits_longer_for_longer_texts_up_to_a_cap() {
        use crate::scheduled_input_runtime::{SUBMIT_DELAY_BASE, SUBMIT_DELAY_MAX, submit_delay};
        assert_eq!(submit_delay("OK"), SUBMIT_DELAY_BASE);
        assert_eq!(
            submit_delay(&"x".repeat(5_000)),
            SUBMIT_DELAY_BASE + std::time::Duration::from_millis(100)
        );
        assert_eq!(submit_delay(&"x".repeat(1_000_000)), SUBMIT_DELAY_MAX);
    }

    #[test]
    fn pasting_into_an_ssh_agent_sends_a_forwarded_bracketed_paste() {
        use muxdock_core::vt::parser::VtSink;
        let mut fixture = repeat_fixture(AgentTool::ClaudeCode);
        fixture.app.sessions[0]
            .as_ref()
            .unwrap()
            .screen
            .lock()
            .unwrap()
            .csi_dispatch(b'h', &[9001], b"?");
        fixture.app.inject_text_to_session_pty(0, "a\nb");
        assert_eq!(
            *fixture.output.lock().unwrap(),
            muxdock_core::vt::paste::forwarded_bracketed_paste_bytes("a\nb", true)
        );
        // A shell on an SSH tab keeps the plain key burst.
        fixture.output.lock().unwrap().clear();
        fixture.app.sessions[0].as_mut().unwrap().tool = muxdock_core::tool::ToolKind::Shell;
        fixture.app.inject_text_to_session_pty(0, "a\nb");
        assert_eq!(
            *fixture.output.lock().unwrap(),
            crate::terminal_handler::terminal_paste_bytes("a\nb", false, true, false)
        );
    }
}
