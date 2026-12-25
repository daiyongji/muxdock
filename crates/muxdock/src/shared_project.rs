//! Native shared-project entry point and session management surface.

use iced::{
    Alignment, Element, Length, Padding, Task,
    widget::{button, column, container, row, scrollable, svg, text},
    window,
};
use muxdock_project_proto::{
    api::{ApiResult, Command, ParticipantRole, SessionDto, SessionStatus, Tool},
    crypto::random_secret,
    invite::ProjectInvite,
};
use muxdock_theme::ThemeTokens;
use muxdock_ui::settings_controls::input_style_fn;
use muxdock_ui::standard_text_edit::{TextInput, text_input};
use muxdock_ui::style::{
    auto_hide_scrollable_style, card_container_style, icon_button_style, primary_button_style,
    secondary_button_style, toggle_button_style,
};
use muxdock_ui::{LayoutScale, SemanticTone, ToIced};
use std::sync::Arc;
use zeroize::Zeroize;

use crate::{
    Message, MuxDockApp,
    session::TerminalSession,
    shared_project_connection::{
        self as connection, Attached, ProjectConnection, ProjectTerminal, ProjectWriter,
        RecentProject, RevivePlan,
    },
};

/// The overlay shrinks with the window below these view-space bounds.
const CARD_MAX_WIDTH: f32 = 760.0;
const CARD_MAX_HEIGHT: f32 = 620.0;
const NICKNAME_WIDTH: f32 = 120.0;
const STEP_NUMBER_WIDTH: f32 = 14.0;
const DISCLOSURE_ICON_SIZE: f32 = 10.0;

/// Published Host bootstrap. Run on the server, so it never executes from here.
const HOST_INSTALL_COMMAND: &str = "curl -fsSL https://www.muxdock.com/install-host.sh | bash";
/// Full deployment steps: tool setup, linger and service activation.
const HOST_GUIDE_URL: &str = "https://www.muxdock.com/zh/download/#linux-host";
const CHEVRON_RIGHT_ICON: &[u8] = include_bytes!("../../../assets/icons/chevron-right.svg");
const CHEVRON_DOWN_ICON: &[u8] = include_bytes!("../../../assets/icons/chevron-down.svg");

#[derive(Default)]
pub struct SharedProjects {
    pub window: Option<window::Id>,
    invite: String,
    nickname: String,
    title: String,
    only_mine: bool,
    busy: bool,
    error: Option<String>,
    active: Option<String>,
    connections: Vec<Arc<ProjectConnection>>,
    recent: Vec<RecentProject>,
    /// The person's own choice; `None` follows [`create_help_expanded`].
    create_help: Option<bool>,
    install_command_copied: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum SessionAction {
    Open,
    Rename,
    Stop,
    Resume,
    Archive,
    RequestControl,
    ReclaimControl,
}

#[derive(Clone)]
pub enum Action {
    Open(window::Id),
    Close,
    Invite(String),
    Nickname(String),
    Title(String),
    Mine(bool),
    Join,
    Recent(RecentProject),
    Create(Tool),
    Session(SessionAction, SessionDto),
    Grant(SessionDto, String),
    Refresh,
    Connected(Result<Arc<ProjectConnection>, String>),
    Completed(Result<ApiResult, String>),
    Attached(Result<Attached, String>),
    /// Enter on a tab whose run is over: continue it in that tab (ADR-0278).
    Revive(usize),
    /// A tab's resume or reopen finished, for the session id it named.
    Revived(Arc<ProjectConnection>, String, Result<Attached, String>),
    ToggleCreateHelp,
    CopyInstallCommand,
    OpenHostGuide,
}
impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedProjectAction(<redacted>)")
    }
}

impl SharedProjects {
    fn create_help_is_expanded(&self) -> bool {
        let has_projects = !self.recent.is_empty() || self.selected().is_some();
        create_help_expanded(self.create_help, has_projects)
    }

    fn selected(&self) -> Option<Arc<ProjectConnection>> {
        self.connections
            .iter()
            .find(|connection| Some(&connection.recent.credential_key) == self.active.as_ref())
            .cloned()
    }
}

impl MuxDockApp {
    pub(crate) fn update_shared_project(&mut self, action: Action) -> Task<Message> {
        if !crate::app_isolation_policy::current().external_work()
            && matches!(
                action,
                Action::Join | Action::Recent(_) | Action::OpenHostGuide
            )
        {
            self.shared_projects.error = Some("隔离验证模式不连接外部共享工程".into());
            return Task::none();
        }
        match action {
            Action::Open(window) => {
                self.shared_projects.window = Some(window);
                self.shared_projects.recent = connection::recent_projects();
                self.shared_projects.install_command_copied = false;
                // Each opening starts on the person's own sessions; 全部会话
                // shows everyone's until the window closes.
                self.shared_projects.only_mine = true;
                // Opening the window is a sign the user wants the project
                // now: retry offline projects instead of waiting up to a
                // minute for the next scheduled attempt (ADR-0235).
                for connection in &self.shared_projects.connections {
                    if !connection.snapshot().online {
                        connection.retry_connection();
                    }
                }
            }
            Action::ToggleCreateHelp => {
                let expanded = self.shared_projects.create_help_is_expanded();
                self.shared_projects.create_help = Some(!expanded);
            }
            Action::CopyInstallCommand => {
                self.shared_projects.install_command_copied = true;
                return iced::clipboard::write(HOST_INSTALL_COMMAND.to_owned());
            }
            Action::OpenHostGuide => {
                return Task::perform(
                    async {
                        muxdock_platform::open_url(HOST_GUIDE_URL)
                            .map(|()| ApiResult::Ok)
                            .map_err(|error| error.to_string())
                    },
                    |result| Message::SharedProject(Action::Completed(result)),
                );
            }
            Action::Close => {
                self.shared_projects.window = None;
                self.shared_projects.invite.zeroize();
                self.shared_projects.invite.clear();
            }
            Action::Invite(value) => self.shared_projects.invite = value,
            Action::Nickname(value) => self.shared_projects.nickname = value,
            Action::Title(value) => self.shared_projects.title = value,
            Action::Mine(value) => self.shared_projects.only_mine = value,
            Action::Join => {
                let invite = match ProjectInvite::from_url(self.shared_projects.invite.trim()) {
                    Ok(invite) => invite,
                    Err(error) => {
                        self.shared_projects.error = Some(error.to_string());
                        return Task::none();
                    }
                };
                if invite.project_id == "admin" {
                    // Admin pairing remains a separate web-only management surface.
                    // Ordinary members never receive this capability or its URL.
                    let url = self.shared_projects.invite.trim().to_owned();
                    let secrets = Arc::clone(&self.secret_store);
                    self.shared_projects.invite.zeroize();
                    self.shared_projects.invite.clear();
                    return Task::perform(
                        async move {
                            connection::remember_admin(&invite, &url, secrets.as_ref())?;
                            muxdock_platform::open_url(&url)
                                .map(|()| ApiResult::Ok)
                                .map_err(|error| error.to_string())
                        },
                        |result| Message::SharedProject(Action::Completed(result)),
                    );
                }
                self.shared_projects.busy = true;
                self.shared_projects.error = None;
                let nickname = self.shared_projects.nickname.trim().to_owned();
                let secrets = Arc::clone(&self.secret_store);
                return Task::perform(connection::join(invite, nickname, secrets), |result| {
                    Message::SharedProject(Action::Connected(result))
                });
            }
            Action::Recent(recent) => {
                if recent.project_id == "admin" {
                    let secrets = Arc::clone(&self.secret_store);
                    return Task::perform(
                        async move {
                            let url = secrets
                                .get(&recent.credential_key)
                                .map_err(|error| error.to_string())?
                                .ok_or("管理员配对凭据不可用")?;
                            muxdock_platform::open_url(&url)
                                .map(|()| ApiResult::Ok)
                                .map_err(|error| error.to_string())
                        },
                        |result| Message::SharedProject(Action::Completed(result)),
                    );
                }
                if let Some(existing) = self
                    .shared_projects
                    .connections
                    .iter()
                    .find(|c| c.recent.credential_key == recent.credential_key)
                {
                    self.shared_projects.active = Some(existing.recent.credential_key.clone());
                    if !existing.snapshot().online {
                        existing.retry_connection();
                    }
                    return Task::none();
                }
                self.shared_projects.busy = true;
                self.shared_projects.error = None;
                let secrets = Arc::clone(&self.secret_store);
                return Task::perform(connection::reconnect(recent, secrets), |result| {
                    Message::SharedProject(Action::Connected(result))
                });
            }
            Action::Connected(result) => {
                self.shared_projects.busy = false;
                match result {
                    Ok(connection) => {
                        self.shared_projects.invite.zeroize();
                        self.shared_projects.invite.clear();
                        let key = connection.recent.credential_key.clone();
                        self.shared_projects
                            .connections
                            .retain(|c| c.recent.credential_key != key);
                        self.shared_projects.connections.push(connection);
                        self.shared_projects.active = Some(key);
                        self.shared_projects.recent = connection::recent_projects();
                    }
                    Err(error) => self.shared_projects.error = Some(error),
                }
            }
            Action::Completed(result) => {
                self.shared_projects.busy = false;
                self.shared_projects.recent = connection::recent_projects();
                if let Err(error) = result {
                    self.shared_projects.error = Some(error);
                }
                if let Some(connection) = self.shared_projects.selected() {
                    return Task::perform(
                        async move {
                            let _ = connection.refresh().await;
                        },
                        |()| Message::Noop,
                    );
                }
            }
            Action::Refresh => {
                if let Some(connection) = self.shared_projects.selected() {
                    self.shared_projects.error = None;
                    self.shared_projects.busy = true;
                    return Task::perform(
                        async move { connection.refresh().await.map(|()| ApiResult::Ok) },
                        |result| Message::SharedProject(Action::Completed(result)),
                    );
                }
            }
            Action::Create(tool) => {
                let Some(connection) = self.shared_projects.selected() else {
                    return Task::none();
                };
                let operation_id = match random_secret() {
                    Ok(id) => id,
                    Err(error) => {
                        self.shared_projects.error = Some(error.to_string());
                        return Task::none();
                    }
                };
                let command = Command::CreateSession {
                    project_id: connection.recent.project_id.clone(),
                    operation_id,
                    tool,
                    title: self.shared_projects.title.trim().into(),
                    cols: 120,
                    rows: 40,
                };
                return self.shared_project_command(connection, command);
            }
            Action::Session(kind, session) => {
                let Some(connection) = self.shared_projects.selected() else {
                    return Task::none();
                };
                if matches!(kind, SessionAction::Open) {
                    if let Some(index) = self.sessions.iter().position(|s| {
                        s.as_ref()
                            .and_then(|s| s.project_share.as_ref())
                            .is_some_and(|p| {
                                p.connection.recent.credential_key
                                    == connection.recent.credential_key
                                    && p.session_id() == session.session_id
                                    && p.run_id() == session.run_id
                            })
                    }) {
                        // The open tab may be the one that went dead: reconnect
                        // it, or take its control back, as well as showing it.
                        if let Some(project) = self.sessions[index]
                            .as_ref()
                            .and_then(|session| session.project_share.as_ref())
                        {
                            project.retry_now();
                        }
                        self.shared_projects.window = None;
                        return self.focus_session(index);
                    }
                    self.shared_projects.busy = true;
                    self.shared_projects.error = None;
                    return Task::perform(
                        async move { connection.attach(session).await },
                        |result| Message::SharedProject(Action::Attached(result)),
                    );
                }
                let operation_id = random_secret().unwrap_or_default();
                let command = match kind {
                    SessionAction::Rename => Command::RenameSession {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        operation_id,
                        title: self.shared_projects.title.trim().into(),
                    },
                    SessionAction::Stop => Command::StopSession {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        operation_id,
                    },
                    SessionAction::Resume => Command::ResumeSession {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        operation_id,
                    },
                    SessionAction::Archive => Command::ArchiveSession {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        operation_id,
                    },
                    SessionAction::RequestControl => Command::RequestControl {
                        session_id: session.session_id,
                        run_id: session.run_id,
                    },
                    SessionAction::ReclaimControl => Command::ReclaimControl {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        control_generation: session.control_generation,
                    },
                    SessionAction::Open => return Task::none(),
                };
                return self.shared_project_command(connection, command);
            }
            Action::Grant(session, participant_id) => {
                let Some(connection) = self.shared_projects.selected() else {
                    return Task::none();
                };
                return self.shared_project_command(
                    connection,
                    Command::GrantControl {
                        session_id: session.session_id,
                        run_id: session.run_id,
                        participant_id,
                        control_generation: session.control_generation,
                    },
                );
            }
            Action::Attached(result) => {
                self.shared_projects.busy = false;
                match result {
                    Ok(attached) => self.install_shared_project_terminal(&attached),
                    Err(error) => {
                        self.shared_projects.error = Some(format!("打开会话失败：{error}"));
                    }
                }
            }
            Action::Revive(session_idx) => return self.revive_shared_project_tab(session_idx),
            Action::Revived(connection, session_id, result) => {
                connection.end_revive(&session_id);
                match result {
                    Ok(attached) => self.install_shared_project_terminal(&attached),
                    Err(error) => self.flash(format!("没能继续这个共享工程会话：{error}")),
                }
            }
        }
        Task::none()
    }

    /// Enter on a shared-project tab whose run is over: open the Host's newer
    /// run, or resume the stopped session, and show it in this same tab
    /// (ADR-0278). A reason flashes when this participant cannot resume it.
    fn revive_shared_project_tab(&mut self, session_idx: usize) -> Task<Message> {
        let Some((connection, session_id, plan)) = self
            .sessions
            .get(session_idx)
            .and_then(Option::as_ref)
            .and_then(|session| session.project_share.as_ref())
            .and_then(|project| {
                Some((
                    Arc::clone(&project.connection),
                    project.session_id().to_owned(),
                    project.revive_plan()?,
                ))
            })
        else {
            return Task::none();
        };
        if let RevivePlan::Unavailable(why) = plan {
            self.flash(why);
            return Task::none();
        }
        if !connection.begin_revive(&session_id) {
            return Task::none();
        }
        Task::perform(
            async move {
                let result = match plan {
                    RevivePlan::Open(session) => connection.attach(session).await,
                    RevivePlan::Resume(session) => resume_and_attach(&connection, session).await,
                    RevivePlan::Unavailable(why) => Err(why.to_owned()),
                };
                Action::Revived(connection, session_id, result)
            },
            Message::SharedProject,
        )
    }

    fn shared_project_command(
        &mut self,
        connection: Arc<ProjectConnection>,
        command: Command,
    ) -> Task<Message> {
        self.shared_projects.busy = true;
        self.shared_projects.error = None;
        let operation_id = match &command {
            Command::CreateSession { operation_id, .. }
            | Command::RenameSession { operation_id, .. }
            | Command::StopSession { operation_id, .. }
            | Command::ResumeSession { operation_id, .. }
            | Command::ArchiveSession { operation_id, .. } => Some(operation_id.clone()),
            _ => None,
        };
        let open_after = matches!(
            command,
            Command::CreateSession { .. } | Command::ResumeSession { .. }
        );
        Task::perform(
            async move {
                let result = request_once(&connection, command, operation_id).await;
                if open_after && let Ok(ApiResult::Session { session }) = &result {
                    let session = session.clone();
                    let _ = connection.refresh().await;
                    return Action::Attached(connection.attach(session).await);
                }
                Action::Completed(result)
            },
            Message::SharedProject,
        )
    }

    /// The open tab that shows an older run of `attached`'s session, if any:
    /// the new run takes its place instead of opening another tab
    /// (ADR-0278). The focused tab wins over others.
    fn shared_project_tab_to_replace(&self, attached: &Attached) -> Option<usize> {
        let older_run = |idx: usize| {
            self.sessions
                .get(idx)
                .and_then(Option::as_ref)
                .and_then(|session| session.project_share.as_ref())
                .is_some_and(|project| {
                    project.connection.recent.credential_key
                        == attached.connection.recent.credential_key
                        && project.session_id() == attached.session.session_id
                        && project.run_id() != attached.session.run_id
                })
        };
        self.focused_session_idx()
            .filter(|&idx| older_run(idx))
            .or_else(|| (0..self.sessions.len()).find(|&idx| older_run(idx)))
    }

    pub(crate) fn install_shared_project_terminal(&mut self, attached: &Attached) {
        let project_terminal = ProjectTerminal::new(attached);
        let replaced = self
            .shared_project_tab_to_replace(attached)
            .and_then(|old| self.locate_terminal(old));
        let (window, leaf, at) = if let Some(place) = replaced {
            place
        } else {
            let Some(window) = self
                .shared_projects
                .window
                .or_else(|| self.active_window_id())
            else {
                return;
            };
            let Some(focused) = self.windows.get(&window).and_then(|win| win.tree.focused()) else {
                return;
            };
            let at = self
                .windows
                .get(&window)
                .and_then(|win| win.tree.tabs_of(focused))
                .map_or(0, |(tabs, _)| tabs.len());
            (window, focused, at)
        };
        let tool = tool_kind(attached.session.tool);
        let screen = attached.runtime.screen();
        self.apply_mirror_screen_config(&screen);
        let session = TerminalSession {
            screen,
            terminal_runtime: Arc::clone(&attached.runtime),
            writer: Arc::new(std::sync::Mutex::new(Box::new(ProjectWriter::new(
                attached,
            )))),
            profile_id: String::new(),
            profile_name: attached.session.title.clone(),
            tool,
            cwd: attached
                .connection
                .snapshot()
                .project
                .map_or_else(String::new, |p| p.path),
            program: "shared-project".into(),
            adapter: Arc::new(std::sync::Mutex::new(
                muxdock_core::agent::AgentAdapter::Shell,
            )),
            pty: None,
            exited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            exit_watch_armed: true,
            session_entry_id: None,
            dock_target: crate::session::DockTarget::Unsupported,
            started_at: std::time::SystemTime::now(),
            activity: Arc::new(crate::session::SessionActivity::default()),
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: Some(project_terminal),
        };
        let session_idx = self.install_session(session);
        if let Some(win) = self.windows.get_mut(&window) {
            win.tree
                .insert_tab(leaf, at, crate::session::term_view(session_idx));
        }
        if replaced.is_some() {
            // The old run's tab moved one place right when the new one went
            // in; closing it detaches from the old run.
            self.close_tab(window, leaf, at + 1);
        }
        self.shared_projects.window = None;
        self.sync_tab_to_leaf_grid(window, leaf, at);
        self.flash(if replaced.is_some() {
            "已在原标签继续这个共享工程会话"
        } else {
            "已打开共享工程会话；关闭标签不会停止服务器会话"
        });
    }

    pub(crate) fn shared_project_view(&self) -> Element<'_, Message> {
        let state = &self.shared_projects;
        let theme = &self.theme;
        let layout = LayoutScale::identity();
        let header = row![
            column![
                text("共享工程")
                    .size(layout.text_size_xl())
                    .color(theme.text_primary.to_iced()),
                text("服务器后台运行 · 共用工程目录与模型配置 · 关闭终端标签仅退出查看")
                    .size(layout.text_size_sm())
                    .color(theme.text_secondary.to_iced()),
            ]
            .spacing(layout.padding_xs())
            .width(Length::Fill),
            compact_button("关闭", layout)
                .style(secondary_button_style(theme, layout))
                .on_press(Message::SharedProject(Action::Close)),
        ]
        .align_y(Alignment::Center)
        .spacing(layout.padding_md());

        let mut sections = column![
            join_section(state, theme, layout),
            create_help_section(state, theme, layout),
        ]
        .spacing(layout.padding_lg());
        if !state.recent.is_empty() {
            sections = sections.push(recent_section(state, theme, layout));
        }
        if let Some(connection) = state.selected() {
            sections = sections.push(connection_section(
                state,
                &connection.recent.label,
                &connection.snapshot(),
                theme,
                layout,
            ));
        }

        // The scrollbar is drawn over the right edge. This inset keeps it off the
        // session cards; the header shares it so both right edges line up.
        let scrollbar_inset = Padding {
            right: layout.padding_md(),
            ..Padding::ZERO
        };
        // The session buttons can be well below the invite form. Keep the
        // result visible even when the user scrolled down to click Open.
        let mut heading = column![header].spacing(layout.padding_sm());
        if let Some(error) = &state.error {
            heading = heading.push(error_text(error.clone(), theme, layout));
        } else if state.busy {
            heading = heading.push(text("正在等待主机响应…").size(layout.text_size_sm()));
        }
        let header = container(heading).padding(scrollbar_inset);
        let body = container(sections)
            .width(Length::Fill)
            .padding(scrollbar_inset);
        let card = container(
            column![
                header,
                scrollable(body).style(auto_hide_scrollable_style(theme))
            ]
            .spacing(layout.padding_lg()),
        )
        .padding(layout.padding_xl())
        .width(Length::Fill)
        .max_width(layout.scale(CARD_MAX_WIDTH))
        .max_height(layout.scale(CARD_MAX_HEIGHT))
        .style(muxdock_ui::modal_card_style(theme, layout));
        muxdock_ui::modal::modal_shell_with_padding(
            card.into(),
            Message::SharedProject(Action::Close),
            theme,
            Padding::new(layout.padding_xl()),
        )
    }
}

fn join_section<'a>(
    state: &'a SharedProjects,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let join = button(
        text(if state.busy {
            "连接中…"
        } else {
            "加入工程"
        })
        .size(layout.text_size_md()),
    )
    .padding([layout.padding_sm(), layout.padding_lg()])
    .style(primary_button_style(theme, layout))
    .on_press_maybe((!state.busy).then_some(Message::SharedProject(Action::Join)));
    column![
        section_label("加入工程", theme, layout),
        row![
            styled_input(
                "粘贴工程邀请（或管理员配对链接）",
                &state.invite,
                theme,
                layout
            )
            .secure(true)
            .on_input(|v| Message::SharedProject(Action::Invite(v))),
            styled_input("你的昵称", &state.nickname, theme, layout)
                .on_input(|v| Message::SharedProject(Action::Nickname(v)))
                .width(layout.scale(NICKNAME_WIDTH)),
            join,
        ]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm()),
    ]
    .spacing(layout.padding_sm())
    .into()
}

/// Creating a project is a server and browser task, so someone who opens this
/// surface without an invitation needs the route there. It only gets in the way
/// once they have a project, unless they ask for it.
const fn create_help_expanded(choice: Option<bool>, has_projects: bool) -> bool {
    match choice {
        Some(expanded) => expanded,
        None => !has_projects,
    }
}

fn create_help_section<'a>(
    state: &'a SharedProjects,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let expanded = state.create_help_is_expanded();
    let icon_size = layout.scale(DISCLOSURE_ICON_SIZE);
    let tint = theme.text_secondary.to_iced();
    let chevron = svg(svg::Handle::from_memory(if expanded {
        CHEVRON_DOWN_ICON
    } else {
        CHEVRON_RIGHT_ICON
    }))
    .width(Length::Fixed(icon_size))
    .height(Length::Fixed(icon_size))
    .style(move |_theme, _status| svg::Style { color: Some(tint) });
    let toggle = button(
        row![
            chevron,
            text("如何创建共享工程")
                .size(layout.text_size_sm())
                .color(tint),
        ]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm()),
    )
    .padding(Padding {
        top: layout.padding_xs(),
        right: layout.padding_sm(),
        bottom: layout.padding_xs(),
        left: 0.0,
    })
    .style(icon_button_style(theme, false, layout))
    .on_press(Message::SharedProject(Action::ToggleCreateHelp));
    if !expanded {
        return toggle.into();
    }

    let body_text = |copy: &'static str| {
        text(copy)
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced())
            .width(Length::Fill)
    };
    let step = |number: &'static str, content: Element<'a, Message>| {
        row![
            text(number)
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced())
                .width(Length::Fixed(layout.scale(STEP_NUMBER_WIDTH))),
            content,
        ]
        .spacing(layout.padding_xs())
    };
    let code_background = theme.bg_input.to_iced();
    let code_border = theme.border_subtle.to_iced();
    let code_border_width = layout.border_thin();
    let code_radius = layout.border_radius_sm();
    let install_command = row![
        container(
            text(HOST_INSTALL_COMMAND)
                .font(iced::Font::MONOSPACE)
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced()),
        )
        .padding([layout.padding_xs(), layout.padding_sm()])
        .width(Length::Fill)
        .style(move |_theme| container::Style {
            background: Some(iced::Background::Color(code_background)),
            border: iced::Border {
                color: code_border,
                width: code_border_width,
                radius: code_radius.into(),
            },
            ..Default::default()
        }),
        compact_button(
            if state.install_command_copied {
                "已复制"
            } else {
                "复制"
            },
            layout,
        )
        .style(secondary_button_style(theme, layout))
        .on_press(Message::SharedProject(Action::CopyInstallCommand)),
    ]
    .align_y(Alignment::Center)
    .spacing(layout.padding_sm());

    let guide = container(
        column![
            body_text(
                "共享工程运行在你自己的 Linux 服务器上。这里只负责加入；创建工程需要先部署 Host，再到网页管理台操作。"
            ),
            step(
                "1",
                column![
                    body_text("在服务器上，用运行 Agent 的普通账号安装 Host，不要使用 root"),
                    install_command,
                ]
                .spacing(layout.padding_xs())
                .into(),
            ),
            step(
                "2",
                body_text(
                    "用 muxdock-hostctl 初始化 Host，中继可用官方的 wss://share.muxdock.com/projects/v1/ws，保存输出的管理员邀请，再启动服务"
                )
                .into(),
            ),
            step(
                "3",
                body_text("把管理员邀请粘贴到上方输入框，点“加入工程”，浏览器会打开网页管理台").into(),
            ),
            step(
                "4",
                body_text("在管理台添加工程（目录需已存在于初始化时的 --root 下），再创建邀请发给队友")
                    .into(),
            ),
            compact_button("查看完整部署步骤", layout)
                .style(secondary_button_style(theme, layout))
                .on_press(Message::SharedProject(Action::OpenHostGuide)),
        ]
        .spacing(layout.padding_sm()),
    )
    .padding(layout.padding_md())
    .width(Length::Fill)
    .style(card_container_style(theme, layout));

    column![toggle, guide].spacing(layout.padding_xs()).into()
}

fn recent_section<'a>(
    state: &'a SharedProjects,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut recents = row![].spacing(layout.padding_sm());
    for recent in &state.recent {
        recents = recents.push(
            compact_button(recent.label.clone(), layout)
                .style(secondary_button_style(theme, layout))
                .on_press_maybe(
                    (!state.busy).then(|| Message::SharedProject(Action::Recent(recent.clone()))),
                ),
        );
    }
    column![section_label("最近工程", theme, layout), recents.wrap()]
        .spacing(layout.padding_sm())
        .into()
}

fn connection_section<'a>(
    state: &'a SharedProjects,
    label: &str,
    snapshot: &connection::ProjectSnapshot,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let participant = snapshot.participant.as_ref();
    let actor = participant.map_or("", |p| p.participant_id.as_str());
    let engineer = participant.is_some_and(|p| p.role == ParticipantRole::Engineer);
    let enabled = snapshot.online && engineer && !state.busy;
    let can_open = snapshot.online && !state.busy;
    let can_rename = enabled && !state.title.trim().is_empty();

    let (tone, connection_label) = if snapshot.online {
        (SemanticTone::Running, "已连接")
    } else {
        (SemanticTone::Waiting, "正在重连 / 离线")
    };
    let filter = |label: &'static str, only_mine: bool| {
        compact_button(label, layout)
            .style(toggle_button_style(
                theme,
                state.only_mine == only_mine,
                layout,
            ))
            .on_press(Message::SharedProject(Action::Mine(only_mine)))
    };
    let mut section = column![
        row![
            muxdock_ui::badges::status_dot(tone, true, theme, layout),
            text(format!("{label} · {connection_label}"))
                .size(layout.text_size_lg())
                .color(theme.text_primary.to_iced())
                .width(Length::Fill),
            filter("我的会话", true),
            filter("全部会话", false),
            compact_button("刷新", layout)
                .style(secondary_button_style(theme, layout))
                .on_press_maybe((!state.busy).then_some(Message::SharedProject(Action::Refresh))),
        ]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm()),
    ]
    .spacing(layout.padding_sm());
    if let Some(project) = &snapshot.project {
        section = section.push(
            text(format!("共同目录：{}", project.path))
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced()),
        );
    }
    if let Some(error) = snapshot.error.clone() {
        section = section.push(error_text(error, theme, layout));
    }

    let mut create = row![
        styled_input(
            "会话名称（新建或重命名时使用）",
            &state.title,
            theme,
            layout
        )
        .on_input(|v| Message::SharedProject(Action::Title(v)))
    ]
    .align_y(Alignment::Center)
    .spacing(layout.padding_sm());
    for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode] {
        let allowed = snapshot
            .project
            .as_ref()
            .is_some_and(|p| p.allowed_tools.contains(&tool) && !p.draining);
        create = create.push(
            compact_button(format!("新建 {}", tool_kind(tool).display_name()), layout)
                .style(secondary_button_style(theme, layout))
                .on_press_maybe(
                    (enabled && allowed).then_some(Message::SharedProject(Action::Create(tool))),
                ),
        );
    }
    section = section.push(create);

    let mut visible_sessions = 0_usize;
    for session in snapshot
        .sessions
        .iter()
        .filter(|s| !state.only_mine || s.owner_id == actor)
    {
        visible_sessions += 1;
        let owner = snapshot
            .participants
            .iter()
            .find(|p| p.participant_id == session.owner_id)
            .map_or(session.owner_id.as_str(), |p| p.nickname.as_str());
        let own = session.owner_id == actor;
        let access = SessionAccess {
            own,
            can_open,
            enabled,
            can_rename,
        };
        let requests: Vec<ControlRequest> = snapshot
            .requests
            .iter()
            .filter(|(requested_session, _)| own && requested_session == &session.session_id)
            .map(|(_, participant_id)| ControlRequest {
                nickname: snapshot
                    .participants
                    .iter()
                    .find(|p| &p.participant_id == participant_id)
                    .map_or_else(|| participant_id.clone(), |p| p.nickname.clone()),
                participant_id: participant_id.clone(),
            })
            .collect();
        section = section.push(session_card(
            session, owner, access, &requests, theme, layout,
        ));
    }
    if visible_sessions == 0 {
        let others = !snapshot.sessions.is_empty();
        section = section.push(
            text(if others {
                "你还没有会话；点“全部会话”看其他成员的"
            } else {
                "暂无会话"
            })
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
        );
    }

    section
        .push(
            text(format!(
                "工程成员：{}",
                snapshot
                    .participants
                    .iter()
                    .map(|p| format!("{} ({})", p.nickname, role_label(p.role)))
                    .collect::<Vec<_>>()
                    .join(" · ")
            ))
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
        )
        .into()
}

/// What the local participant may do with one session right now.
#[derive(Clone, Copy)]
struct SessionAccess {
    own: bool,
    can_open: bool,
    enabled: bool,
    can_rename: bool,
}

/// Another participant waiting for the owner to hand over a session.
struct ControlRequest {
    nickname: String,
    participant_id: String,
}

fn session_card<'a>(
    session: &SessionDto,
    owner: &str,
    access: SessionAccess,
    requests: &[ControlRequest],
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let status = row![
        muxdock_ui::badges::status_dot(status_tone(session.status), true, theme, layout),
        text(status_label(session.status))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    ]
    .align_y(Alignment::Center)
    .spacing(layout.padding_sm());
    let mut content = column![
        row![
            column![
                text(session.title.clone())
                    .size(layout.text_size_lg())
                    .color(theme.text_primary.to_iced()),
                text(format!(
                    "{} · {owner}",
                    tool_kind(session.tool).display_name()
                ))
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced()),
            ]
            .spacing(layout.padding_xs())
            .width(Length::Fill),
            status,
        ]
        .align_y(Alignment::Center)
        .spacing(layout.padding_md()),
        session_controls(session, access, theme, layout),
    ]
    .spacing(layout.padding_sm());
    if !requests.is_empty() {
        let mut approvals = row![].spacing(layout.padding_sm());
        for request in requests {
            approvals = approvals.push(
                compact_button(format!("批准 {} 控制", request.nickname), layout)
                    .style(primary_button_style(theme, layout))
                    .on_press_maybe(access.enabled.then(|| {
                        Message::SharedProject(Action::Grant(
                            session.clone(),
                            request.participant_id.clone(),
                        ))
                    })),
            );
        }
        content = content.push(approvals.wrap());
    }
    container(content)
        .padding(layout.padding_md())
        .width(Length::Fill)
        .style(card_container_style(theme, layout))
        .into()
}

fn session_controls<'a>(
    session: &SessionDto,
    access: SessionAccess,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let SessionAccess {
        own,
        can_open,
        enabled,
        can_rename,
    } = access;
    let running = session.status == SessionStatus::Running;
    let active = running || session.status == SessionStatus::Starting;
    let control = |label: &'static str, action: SessionAction, allowed: bool| {
        compact_button(label, layout)
            .style(secondary_button_style(theme, layout))
            .on_press_maybe(
                allowed.then(|| Message::SharedProject(Action::Session(action, session.clone()))),
            )
    };
    let mut controls = row![control(
        if session.status == SessionStatus::Starting {
            "准备中 / 打开"
        } else {
            "打开"
        },
        SessionAction::Open,
        can_open && active,
    )]
    .spacing(layout.padding_sm());
    if own {
        controls = controls
            .push(control("重命名", SessionAction::Rename, can_rename))
            .push(control("停止", SessionAction::Stop, enabled && active))
            .push(control(
                "续接",
                SessionAction::Resume,
                enabled && !active && session.native_session_id.is_some(),
            ))
            .push(control(
                "归档",
                SessionAction::Archive,
                enabled && !active && session.status != SessionStatus::Archived,
            ))
            .push(control(
                "收回控制",
                SessionAction::ReclaimControl,
                enabled && running,
            ));
    } else {
        controls = controls.push(control(
            "申请控制",
            SessionAction::RequestControl,
            enabled && running,
        ));
    }
    controls.wrap().into()
}

/// Send one lifecycle `command`. A mutation that timed out is looked up by
/// its operation id, never sent again.
async fn request_once(
    connection: &ProjectConnection,
    command: Command,
    operation_id: Option<String>,
) -> Result<ApiResult, String> {
    let result = connection.request(command).await;
    if result
        .as_ref()
        .is_err_and(|error| error.contains("timed out"))
        && let Some(operation_id) = operation_id
    {
        // Query this actor's durable result; never replay a mutation.
        if let Ok(recorded) = connection
            .request(Command::GetOperation { operation_id })
            .await
        {
            return Ok(recorded);
        }
    }
    result
}

/// Resume a stopped `session` on the Host and attach to the run it starts.
async fn resume_and_attach(
    connection: &Arc<ProjectConnection>,
    session: SessionDto,
) -> Result<Attached, String> {
    let operation_id = random_secret().map_err(|error| error.to_string())?;
    let command = Command::ResumeSession {
        session_id: session.session_id,
        run_id: session.run_id,
        operation_id: operation_id.clone(),
    };
    match request_once(connection, command, Some(operation_id)).await? {
        ApiResult::Session { session } => {
            let _ = connection.refresh().await;
            connection.attach(session).await
        }
        _ => Err("主机没有返回续接后的会话".into()),
    }
}

fn section_label<'a>(
    label: &'static str,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    text(label)
        .size(layout.text_size_sm())
        .color(theme.text_secondary.to_iced())
        .into()
}

fn error_text<'a>(
    message: String,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    text(message)
        .size(layout.text_size_sm())
        .color(theme.error.to_iced())
        .into()
}

fn styled_input<'a>(
    placeholder: &str,
    value: &str,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> TextInput<'a, Message> {
    text_input(placeholder, value)
        .padding(layout.padding_sm())
        .size(layout.text_size_md())
        .style(input_style_fn(theme, layout, false))
}

fn compact_button<'a>(
    label: impl text::IntoFragment<'a>,
    layout: LayoutScale,
) -> iced::widget::Button<'a, Message> {
    button(text(label).size(layout.text_size_sm()))
        .padding([layout.padding_xs(), layout.padding_md()])
}

const fn status_label(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Starting => "启动中",
        SessionStatus::Running => "运行中",
        SessionStatus::Exited => "已结束",
        SessionStatus::Interrupted => "中断 / 待确认",
        SessionStatus::Archived => "已归档",
    }
}

const fn status_tone(status: SessionStatus) -> SemanticTone {
    match status {
        SessionStatus::Starting => SemanticTone::Waiting,
        SessionStatus::Running => SemanticTone::Running,
        SessionStatus::Interrupted => SemanticTone::Warning,
        SessionStatus::Exited | SessionStatus::Archived => SemanticTone::Muted,
    }
}

const fn role_label(role: ParticipantRole) -> &'static str {
    match role {
        ParticipantRole::Engineer => "工程师",
        ParticipantRole::Observer => "观察者",
    }
}

fn tool_kind(tool: Tool) -> muxdock_core::tool::ToolKind {
    match tool {
        Tool::Claude => muxdock_core::tool::ToolKind::ClaudeCode,
        Tool::Codex => muxdock_core::tool::ToolKind::Codex,
        Tool::OpenCode => muxdock_core::tool::ToolKind::OpenCode,
    }
}

#[cfg(test)]
mod view_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn fixture_snapshot() -> connection::ProjectSnapshot {
        use muxdock_project_proto::api::{ParticipantDto, ProjectDto};
        let participant = |id: &str, nickname: &str, role| ParticipantDto {
            participant_id: id.to_owned(),
            project_id: "p1".to_owned(),
            nickname: nickname.to_owned(),
            role,
            revoked: false,
        };
        let session = |id: &str, owner: &str, title: &str, tool, status, native: bool| SessionDto {
            session_id: id.to_owned(),
            project_id: "p1".to_owned(),
            owner_id: owner.to_owned(),
            run_id: "r1".to_owned(),
            title: title.to_owned(),
            tool,
            status,
            controller_id: None,
            controller_connection_id: None,
            control_generation: 0,
            cols: 80,
            rows: 24,
            created_at_ms: 0,
            native_session_id: native.then(|| "native".to_owned()),
        };
        let me = participant("me", "carol", ParticipantRole::Engineer);
        connection::ProjectSnapshot {
            online: true,
            connection_id: Some("c1".to_owned()),
            participant: Some(me.clone()),
            project: Some(ProjectDto {
                project_id: "p1".to_owned(),
                name: "kestrelgen".to_owned(),
                path: "/git/kestrelgen".to_owned(),
                allowed_tools: vec![Tool::Claude, Tool::Codex],
                max_sessions: 8,
                max_sessions_per_participant: 2,
                draining: false,
            }),
            sessions: vec![
                session(
                    "s1",
                    "me",
                    "重构分析流程",
                    Tool::Claude,
                    SessionStatus::Running,
                    true,
                ),
                session(
                    "s2",
                    "lin",
                    "修复上传超时",
                    Tool::Codex,
                    SessionStatus::Starting,
                    false,
                ),
                session(
                    "s3",
                    "me",
                    "整理测试数据",
                    Tool::OpenCode,
                    SessionStatus::Interrupted,
                    true,
                ),
                session(
                    "s4",
                    "me",
                    "旧的探索会话",
                    Tool::Claude,
                    SessionStatus::Archived,
                    false,
                ),
            ],
            participants: vec![me, participant("lin", "lin", ParticipantRole::Observer)],
            requests: vec![("s1".to_owned(), "lin".to_owned())],
            error: None,
            reconnecting: false,
            upload_max_bytes: muxdock_project_proto::upload::UPLOAD_MAX_BYTES,
            transcript_read: true,
            terminal_errors: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn create_help_opens_only_until_a_project_exists() {
        assert!(create_help_expanded(None, false));
        assert!(!create_help_expanded(None, true));
    }

    #[test]
    fn an_explicit_create_help_choice_wins_over_the_default() {
        assert!(create_help_expanded(Some(true), true));
        assert!(!create_help_expanded(Some(false), false));
    }

    #[test]
    fn toggling_create_help_flips_what_is_shown() {
        let mut app = MuxDockApp::new_inner();
        app.shared_projects.recent.clear();
        assert!(app.shared_projects.create_help_is_expanded());
        drop(app.update_shared_project(Action::ToggleCreateHelp));
        assert!(!app.shared_projects.create_help_is_expanded());
        drop(app.update_shared_project(Action::ToggleCreateHelp));
        assert!(app.shared_projects.create_help_is_expanded());
    }

    #[test]
    fn the_window_opens_on_my_sessions() {
        let mut app = MuxDockApp::new_inner();
        let window = app.active_window_id().unwrap();
        drop(app.update_shared_project(Action::Open(window)));
        assert!(app.shared_projects.only_mine);
        drop(app.update_shared_project(Action::Mine(false)));
        assert!(!app.shared_projects.only_mine);
        drop(app.update_shared_project(Action::Close));
        drop(app.update_shared_project(Action::Open(window)));
        assert!(app.shared_projects.only_mine);
    }

    #[test]
    fn copied_feedback_lasts_until_the_overlay_reopens() {
        let mut app = MuxDockApp::new_inner();
        let window = app.active_window_id().unwrap();
        drop(app.update_shared_project(Action::CopyInstallCommand));
        assert!(app.shared_projects.install_command_copied);
        drop(app.update_shared_project(Action::Open(window)));
        assert!(!app.shared_projects.install_command_copied);
    }

    #[test]
    fn create_help_builds_expanded_and_collapsed() {
        let theme = muxdock_theme::dark_plus();
        let layout = LayoutScale::identity();
        for choice in [Some(true), Some(false)] {
            let state = SharedProjects {
                create_help: choice,
                ..SharedProjects::default()
            };
            let _ = create_help_section(&state, &theme, layout);
        }
    }

    #[test]
    fn session_states_show_people_facing_labels() {
        for (status, expected) in [
            (SessionStatus::Starting, "启动中"),
            (SessionStatus::Running, "运行中"),
            (SessionStatus::Exited, "已结束"),
            (SessionStatus::Interrupted, "中断 / 待确认"),
            (SessionStatus::Archived, "已归档"),
        ] {
            assert_eq!(status_label(status), expected);
        }
        assert_eq!(role_label(ParticipantRole::Engineer), "工程师");
        assert_eq!(role_label(ParticipantRole::Observer), "观察者");
    }

    #[test]
    fn connection_section_builds_for_online_and_offline_snapshots() {
        let theme = muxdock_theme::dark_plus();
        let layout = LayoutScale::identity();
        let state = SharedProjects::default();
        let mut snapshot = fixture_snapshot();
        let _ = connection_section(&state, "工程", &snapshot, &theme, layout);
        snapshot.online = false;
        snapshot.error = Some("连接已断开".to_owned());
        snapshot.sessions.clear();
        let _ = connection_section(&state, "工程", &snapshot, &theme, layout);
    }

    /// History then the live grid: everything a person can scroll to.
    fn screen_lines(screen: &muxdock_core::vt::ScreenBuffer) -> Vec<String> {
        let mut lines: Vec<String> = (0..screen.scrollback_rows())
            .map(|i| {
                screen
                    .scrollback_row(i)
                    .iter()
                    .map(|cell| cell.ch)
                    .collect()
            })
            .collect();
        lines.extend((0..screen.size().rows).map(|row| screen.row_text(row)));
        lines
    }

    #[test]
    fn a_shared_project_tab_follows_the_hosts_reflow_through_resizes() {
        use muxdock_core::MutexExt;
        use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
        let app = MuxDockApp::new_inner();
        // Hosts before ADR-0288 reflow a Claude grid on resize; a desktop
        // Live Share host and newer Hosts leave it to Claude. The tab's
        // screen must do what its source does either way.
        for host_app_managed in [false, true] {
            let mut host = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 8 }));
            host.sink_mut().set_scrollback_capacity(1000);
            host.sink_mut().set_app_managed_screen(host_app_managed);
            let frame = |cols: u16| format!("{}\r\n> 继续", "─".repeat(usize::from(cols)));
            let start = format!(
                "● 调整 Max 的步骤已经写进生产改造手册，新增 B12 一节。\r\n\r\n{}",
                frame(40)
            );
            host.feed(start.as_bytes());
            let bootstrap = host
                .export_terminal_bootstrap(muxdock_share_proto::payload::TerminalSeq::new(0))
                .unwrap();
            let (_, runtime) = crate::session::TerminalRuntime::from_bootstrap(bootstrap).unwrap();
            let screen = runtime.screen();
            app.apply_mirror_screen_config(&screen);
            // The controller zooms and drags the window: each resize reaches
            // the Host first, then comes back in order with Claude's repaint,
            // which erases the frame rows it drew at the previous width.
            for (cols, rows) in [(24, 8), (40, 8), (30, 7), (52, 9), (40, 8)] {
                host.sink_mut().resize(ScreenSize { cols, rows });
                runtime.apply_relay_resize(cols, rows);
                let repaint = format!("\x1b[2K\x1b[1A\x1b[2K\r{}", frame(cols));
                host.feed(repaint.as_bytes());
                runtime.apply_relay_output_classified(repaint.as_bytes());
            }
            assert_eq!(
                screen_lines(&screen.lock_or_recover()),
                screen_lines(host.sink()),
                "host_app_managed = {host_app_managed}"
            );
        }
    }
}
