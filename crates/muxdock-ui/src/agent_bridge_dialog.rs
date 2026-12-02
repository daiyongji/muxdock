//! Host and Client controls for Agent Bridge.

use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Element, Length};
use muxdock_theme::ThemeTokens;
use std::fmt;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::style::{SemanticTone, tone_color, with_alpha};
use crate::theme_ext::ToIced;

#[derive(Clone, PartialEq, Eq)]
pub struct AgentBridgeDialogState {
    pub mode: AgentBridgeMode,
    pub host_broker_url: String,
    pub host_provider: AgentBridgeProvider,
    pub host_workspace: String,
    pub host_status: AgentBridgeHostStatus,
    pub host_invite_ready: bool,
    pub host_error: Option<String>,
    pub host_notice: Option<String>,
    pub invite: String,
    pub workspace: String,
    pub target: AgentBridgeTarget,
    pub ssh_host: String,
    pub ssh_user: String,
    pub ssh_port: String,
    pub ssh_cwd: String,
    pub command: String,
    pub client_status: AgentBridgeClientStatus,
    pub client_error: Option<String>,
    pub test_running: bool,
    pub test_result: Option<String>,
    pub test_error: Option<String>,
}

// Keep debug output useful for lifecycle diagnostics without exposing paths,
// commands, invite tokens, or provider error text from the dialog fields.
impl fmt::Debug for AgentBridgeDialogState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentBridgeDialogState")
            .field("mode", &self.mode)
            .field("host_status", &self.host_status)
            .field("host_invite_ready", &self.host_invite_ready)
            .field("has_host_error", &self.host_error.is_some())
            .field("has_host_notice", &self.host_notice.is_some())
            .field("client_status", &self.client_status)
            .field("has_client_error", &self.client_error.is_some())
            .field("has_invite", &!self.invite.is_empty())
            .field("target", &self.target)
            .field("test_running", &self.test_running)
            .field("has_test_result", &self.test_result.is_some())
            .field("has_test_error", &self.test_error.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for AgentBridgeDialogState {
    fn default() -> Self {
        Self {
            mode: AgentBridgeMode::Host,
            host_broker_url: "wss://share.muxdock.com/ws".into(),
            host_provider: AgentBridgeProvider::ClaudeCode,
            host_workspace: String::new(),
            host_status: AgentBridgeHostStatus::Idle,
            host_invite_ready: false,
            host_error: None,
            host_notice: None,
            invite: String::new(),
            workspace: String::new(),
            target: AgentBridgeTarget::Local,
            ssh_host: String::new(),
            ssh_user: String::new(),
            ssh_port: "22".into(),
            ssh_cwd: String::new(),
            command: String::new(),
            client_status: AgentBridgeClientStatus::Idle,
            client_error: None,
            test_running: false,
            test_result: None,
            test_error: None,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBridgeMode {
    #[default]
    Host,
    Client,
    SelfTest,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBridgeProvider {
    #[default]
    ClaudeCode,
    Codex,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBridgeHostStatus {
    #[default]
    Idle,
    Creating,
    WaitingForClient,
    Connected,
    AgentRunning,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBridgeClientStatus {
    #[default]
    Idle,
    Connecting,
    Connected,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBridgeTarget {
    #[default]
    Local,
    Ssh,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentBridgeSshField {
    Host,
    User,
    Port,
    Cwd,
}

#[derive(Clone, PartialEq, Eq)]
pub enum AgentBridgeAction {
    Mode(AgentBridgeMode),
    HostBrokerUrl(String),
    HostProvider(AgentBridgeProvider),
    HostWorkspace(String),
    HostBrowse,
    HostCreate,
    HostCopyInvite,
    HostStartAgent,
    HostDisconnect,
    Invite(String),
    Workspace(String),
    Browse,
    Target(AgentBridgeTarget),
    SshField(AgentBridgeSshField, String),
    Command(String),
    ClientStart,
    ClientStop,
    RunTest,
    Close,
}

impl fmt::Debug for AgentBridgeAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invite(_) => f.debug_tuple("Invite").field(&"<redacted>").finish(),
            Self::Mode(mode) => f.debug_tuple("Mode").field(mode).finish(),
            Self::HostBrokerUrl(value) => f.debug_tuple("HostBrokerUrl").field(value).finish(),
            Self::HostProvider(provider) => f.debug_tuple("HostProvider").field(provider).finish(),
            Self::HostWorkspace(value) => f.debug_tuple("HostWorkspace").field(value).finish(),
            Self::HostBrowse => f.write_str("HostBrowse"),
            Self::HostCreate => f.write_str("HostCreate"),
            Self::HostCopyInvite => f.write_str("HostCopyInvite"),
            Self::HostStartAgent => f.write_str("HostStartAgent"),
            Self::HostDisconnect => f.write_str("HostDisconnect"),
            Self::Workspace(value) => f.debug_tuple("Workspace").field(value).finish(),
            Self::Browse => f.write_str("Browse"),
            Self::Target(target) => f.debug_tuple("Target").field(target).finish(),
            Self::SshField(field, value) => {
                f.debug_tuple("SshField").field(field).field(value).finish()
            }
            Self::Command(value) => f.debug_tuple("Command").field(value).finish(),
            Self::ClientStart => f.write_str("ClientStart"),
            Self::ClientStop => f.write_str("ClientStop"),
            Self::RunTest => f.write_str("RunTest"),
            Self::Close => f.write_str("Close"),
        }
    }
}

pub fn agent_bridge_dialog<'a, Message: Clone + 'a>(
    s: &'a AgentBridgeDialogState,
    send: fn(AgentBridgeAction) -> Message,
    theme: &'a ThemeTokens,
    l: LayoutScale,
) -> Element<'a, Message> {
    let head = column![
        text(tr("Agent Bridge"))
            .size(l.text_size_xl())
            .color(theme.text_primary.to_iced()),
        text(tr(
            "Let an Agent on another machine use this folder or an internal SSH host."
        ))
        .size(l.text_size_sm())
        .color(theme.text_secondary.to_iced())
    ]
    .spacing(l.padding_xs());
    let tabs = row![
        tab(
            "Host",
            s.mode == AgentBridgeMode::Host,
            send(AgentBridgeAction::Mode(AgentBridgeMode::Host)),
            theme,
            l,
            true
        ),
        tab(
            "Client",
            s.mode == AgentBridgeMode::Client,
            send(AgentBridgeAction::Mode(AgentBridgeMode::Client)),
            theme,
            l,
            true
        ),
        tab(
            "Local smoke test",
            s.mode == AgentBridgeMode::SelfTest,
            send(AgentBridgeAction::Mode(AgentBridgeMode::SelfTest)),
            theme,
            l,
            true
        )
    ]
    .spacing(l.padding_xs());
    let body = match s.mode {
        AgentBridgeMode::Host => host(s, send, theme, l),
        AgentBridgeMode::Client => client(s, send, theme, l),
        AgentBridgeMode::SelfTest => test(s, send, theme, l),
    };
    let content =
        scrollable(column![head, tabs, body].spacing(l.padding_md())).height(Length::Fill);
    let footer = row![
        text(tr("Closing this window keeps a connection running."))
            .size(l.text_size_xs())
            .color(theme.text_muted.to_iced())
            .width(Length::Fill),
        button(text(tr("Close")))
            .on_press(send(AgentBridgeAction::Close))
            .padding([l.padding_sm(), l.padding_md()])
            .style(secondary(theme, l))
    ]
    .spacing(l.padding_sm())
    .align_y(Alignment::Center);
    let card = container(
        column![content, footer]
            .spacing(l.padding_md())
            .padding(l.padding_xl()),
    )
    .width(Length::Fixed(l.scale(720.0)))
    .height(Length::Fixed(l.scale(620.0)))
    .style(modal_card_style(theme, l));
    modal_shell(card.into(), send(AgentBridgeAction::Close), theme)
}

fn host<'a, M: Clone + 'a>(
    s: &'a AgentBridgeDialogState,
    send: fn(AgentBridgeAction) -> M,
    t: &'a ThemeTokens,
    l: LayoutScale,
) -> Element<'a, M> {
    let locked = !matches!(s.host_status, AgentBridgeHostStatus::Idle);
    let provider = row![
        tab(
            "Claude Code",
            s.host_provider == AgentBridgeProvider::ClaudeCode,
            send(AgentBridgeAction::HostProvider(
                AgentBridgeProvider::ClaudeCode
            )),
            t,
            l,
            !locked
        ),
        tab(
            "Codex",
            s.host_provider == AgentBridgeProvider::Codex,
            send(AgentBridgeAction::HostProvider(AgentBridgeProvider::Codex)),
            t,
            l,
            !locked
        )
    ]
    .spacing(l.padding_xs());
    let mut browse = button(text(tr("Browse")))
        .padding([l.padding_sm(), l.padding_md()])
        .style(secondary(t, l));
    if !locked {
        browse = browse.on_press(send(AgentBridgeAction::HostBrowse));
    }
    let location = row![
        input(
            "Host working folder",
            &s.host_workspace,
            move |v| send(AgentBridgeAction::HostWorkspace(v)),
            l,
            locked
        ),
        browse
    ]
    .spacing(l.padding_xs());
    let action = match s.host_status {
        AgentBridgeHostStatus::Idle => button(text(tr("Create Bridge")))
            .on_press(send(AgentBridgeAction::HostCreate))
            .style(primary(t, l)),
        AgentBridgeHostStatus::Connected => button(text(tr("Start Agent")))
            .on_press(send(AgentBridgeAction::HostStartAgent))
            .style(primary(t, l)),
        AgentBridgeHostStatus::AgentRunning => {
            button(text(tr("Agent running"))).style(secondary(t, l))
        }
        AgentBridgeHostStatus::Creating => button(text(tr("Creating…"))).style(secondary(t, l)),
        AgentBridgeHostStatus::WaitingForClient => {
            button(text(tr("Waiting for Client"))).style(secondary(t, l))
        }
    }
    .padding([l.padding_sm(), l.padding_md()]);
    let disconnect = locked.then(|| {
        button(text(tr("Disconnect")))
            .on_press(send(AgentBridgeAction::HostDisconnect))
            .padding([l.padding_sm(), l.padding_md()])
            .style(secondary(t, l))
    });
    let invite: Element<'a, M> = if s.host_invite_ready {
        row![text(tr("Bridge invite is ready. Copy it to the Client machine; the token is never shown here.")).size(l.text_size_sm()).color(t.text_secondary.to_iced()).width(Length::Fill), button(text(tr("Copy invite"))).on_press(send(AgentBridgeAction::HostCopyInvite)).padding([l.padding_sm(), l.padding_md()]).style(secondary(t, l))].spacing(l.padding_sm()).into()
    } else {
        text(tr("Create a bridge to generate a one-time invite."))
            .size(l.text_size_xs())
            .color(t.text_muted.to_iced())
            .into()
    };
    let (status, tone) = host_status(s);
    column![
        label("Broker URL", t, l),
        input(
            "wss://broker.example/ws",
            &s.host_broker_url,
            move |v| send(AgentBridgeAction::HostBrokerUrl(v)),
            l,
            locked
        ),
        label("Agent provider", t, l),
        provider,
        location,
        invite,
        panel(status, tone, t, l),
        row![action, disconnect].spacing(l.padding_sm())
    ]
    .spacing(l.padding_sm())
    .into()
}
fn client<'a, M: Clone + 'a>(
    s: &'a AgentBridgeDialogState,
    send: fn(AgentBridgeAction) -> M,
    t: &'a ThemeTokens,
    l: LayoutScale,
) -> Element<'a, M> {
    let locked = !matches!(s.client_status, AgentBridgeClientStatus::Idle);
    let target = row![
        tab(
            "Local folder",
            s.target == AgentBridgeTarget::Local,
            send(AgentBridgeAction::Target(AgentBridgeTarget::Local)),
            t,
            l,
            !locked
        ),
        tab(
            "SSH host",
            s.target == AgentBridgeTarget::Ssh,
            send(AgentBridgeAction::Target(AgentBridgeTarget::Ssh)),
            t,
            l,
            !locked
        )
    ]
    .spacing(l.padding_xs());
    let location = client_location(s, send, t, l, locked);
    let action = if locked {
        button(text(tr("Stop Executor")))
            .on_press(send(AgentBridgeAction::ClientStop))
            .style(secondary(t, l))
    } else {
        button(text(tr("Start Executor")))
            .on_press(send(AgentBridgeAction::ClientStart))
            .style(primary(t, l))
    }
    .padding([l.padding_sm(), l.padding_md()]);
    let (status, tone) = client_status(s);
    column![
        label("HOST INVITE", t, l),
        input(
            "Paste Host invite",
            &s.invite,
            move |v| send(AgentBridgeAction::Invite(v)),
            l,
            locked
        )
        .secure(true),
        target,
        location,
        label(
            "Exact approved command (quoted arguments are allowed)",
            t,
            l
        ),
        input(
            "For example: git status --short",
            &s.command,
            move |v| send(AgentBridgeAction::Command(v)),
            l,
            locked
        ),
        panel(status, tone, t, l),
        action
    ]
    .spacing(l.padding_sm())
    .into()
}
fn client_location<'a, M: Clone + 'a>(
    s: &'a AgentBridgeDialogState,
    send: fn(AgentBridgeAction) -> M,
    t: &'a ThemeTokens,
    l: LayoutScale,
    locked: bool,
) -> Element<'a, M> {
    if s.target == AgentBridgeTarget::Local {
        let mut browse = button(text(tr("Browse")))
            .padding([l.padding_sm(), l.padding_md()])
            .style(secondary(t, l));
        if !locked {
            browse = browse.on_press(send(AgentBridgeAction::Browse));
        }
        row![
            input(
                "Client working folder",
                &s.workspace,
                move |v| send(AgentBridgeAction::Workspace(v)),
                l,
                locked
            ),
            browse
        ]
        .spacing(l.padding_xs())
        .into()
    } else {
        column![
            row![
                input(
                    "Host",
                    &s.ssh_host,
                    move |v| send(AgentBridgeAction::SshField(AgentBridgeSshField::Host, v)),
                    l,
                    locked
                ),
                input(
                    "User",
                    &s.ssh_user,
                    move |v| send(AgentBridgeAction::SshField(AgentBridgeSshField::User, v)),
                    l,
                    locked
                )
            ]
            .spacing(l.padding_xs()),
            row![
                input(
                    "Port",
                    &s.ssh_port,
                    move |v| send(AgentBridgeAction::SshField(AgentBridgeSshField::Port, v)),
                    l,
                    locked
                ),
                input(
                    "Remote folder",
                    &s.ssh_cwd,
                    move |v| send(AgentBridgeAction::SshField(AgentBridgeSshField::Cwd, v)),
                    l,
                    locked
                )
            ]
            .spacing(l.padding_xs())
        ]
        .spacing(l.padding_xs())
        .into()
    }
}
fn test<'a, M: Clone + 'a>(
    s: &'a AgentBridgeDialogState,
    send: fn(AgentBridgeAction) -> M,
    t: &'a ThemeTokens,
    l: LayoutScale,
) -> Element<'a, M> {
    let (msg, tone) = if s.test_running {
        ("Running Host ↔ Client test…", SemanticTone::Running)
    } else if let Some(e) = s.test_error.as_deref() {
        (e, SemanticTone::Error)
    } else if let Some(r) = s.test_result.as_deref() {
        (r, SemanticTone::Success)
    } else {
        (
            "Ready to test the local encrypted route.",
            SemanticTone::Neutral,
        )
    };
    let mut b = button(text(tr(if s.test_running {
        "Testing…"
    } else {
        "Run test"
    })))
    .padding([l.padding_sm(), l.padding_md()])
    .style(primary(t, l));
    if !s.test_running {
        b = b.on_press(send(AgentBridgeAction::RunTest));
    }
    column![
        text(tr(
            "Use this once to verify the local Host ↔ Client route before pairing another machine."
        ))
        .size(l.text_size_sm())
        .color(t.text_secondary.to_iced()),
        panel(msg, tone, t, l),
        b
    ]
    .spacing(l.padding_sm())
    .into()
}
fn host_status(s: &AgentBridgeDialogState) -> (&str, SemanticTone) {
    if let Some(e) = s.host_error.as_deref() {
        return (e, SemanticTone::Error);
    }
    if let Some(n) = s.host_notice.as_deref() {
        return (n, SemanticTone::Success);
    }
    match s.host_status {
        AgentBridgeHostStatus::Idle => ("Ready to create a bridge.", SemanticTone::Neutral),
        AgentBridgeHostStatus::Creating => ("Creating secure bridge…", SemanticTone::Running),
        AgentBridgeHostStatus::WaitingForClient => {
            ("Invite created; waiting for Client.", SemanticTone::Running)
        }
        AgentBridgeHostStatus::Connected => (
            "Client connected. Start the selected Agent when ready.",
            SemanticTone::Success,
        ),
        AgentBridgeHostStatus::AgentRunning => (
            "Agent is running through the connected Client.",
            SemanticTone::Success,
        ),
    }
}
fn client_status(s: &AgentBridgeDialogState) -> (&str, SemanticTone) {
    if let Some(e) = s.client_error.as_deref() {
        return (e, SemanticTone::Error);
    }
    match s.client_status {
        AgentBridgeClientStatus::Idle => ("Ready to connect.", SemanticTone::Neutral),
        AgentBridgeClientStatus::Connecting => ("Connecting to Host…", SemanticTone::Running),
        AgentBridgeClientStatus::Connected => {
            ("Client connected and ready.", SemanticTone::Success)
        }
    }
}
fn label<'a>(v: &'static str, t: &'a ThemeTokens, l: LayoutScale) -> iced::widget::Text<'a> {
    text(tr(v))
        .size(l.text_size_xs())
        .color(t.text_muted.to_iced())
}
fn input<'a, M: Clone + 'a>(
    placeholder: &'static str,
    value: &'a str,
    on_input: impl Fn(String) -> M + 'a,
    l: LayoutScale,
    locked: bool,
) -> crate::standard_text_edit::TextInput<'a, M> {
    let f = crate::standard_text_edit::text_input(placeholder, value)
        .padding(l.padding_sm())
        .width(Length::Fill);
    if locked { f } else { f.on_input(on_input) }
}
fn tab<'a, M: Clone + 'a>(
    v: &'static str,
    selected: bool,
    msg: M,
    t: &'a ThemeTokens,
    l: LayoutScale,
    enabled: bool,
) -> iced::widget::Button<'a, M> {
    let mut b = button(text(tr(v)).size(l.text_size_sm()))
        .padding([l.padding_xs(), l.padding_sm()])
        .style(secondary(t, l));
    if enabled && !selected {
        b = b.on_press(msg);
    }
    b
}
fn panel<'a, M: 'a>(
    msg: &str,
    tone: SemanticTone,
    t: &'a ThemeTokens,
    l: LayoutScale,
) -> Element<'a, M> {
    let color = tone_color(t, tone).to_iced();
    container(text(msg.to_owned()).size(l.text_size_sm()).color(color))
        .padding(l.padding_md())
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(Background::Color(with_alpha(t.bg_input, 0.8).to_iced())),
            border: Border {
                color,
                width: l.border_thin(),
                radius: l.border_radius_sm().into(),
            },
            ..Default::default()
        })
        .into()
}
fn primary(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let active_color = theme.accent.to_iced();
    let hover_color = theme.accent_hover.to_iced();
    let foreground = theme.selection_fg.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(
            if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                hover_color
            } else {
                active_color
            },
        )),
        text_color: foreground,
        border: Border {
            radius: layout.border_radius_sm().into(),
            ..Border::default()
        },
        ..Default::default()
    }
}
fn secondary(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal_color = theme.bg_input.to_iced();
    let hover_color = theme.hover.to_iced();
    let pressed_color = theme.pressed.to_iced();
    let foreground = theme.text_primary.to_iced();
    let border_color = theme.border.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover_color,
            button::Status::Pressed => pressed_color,
            _ => normal_color,
        })),
        text_color: foreground,
        border: Border {
            color: border_color,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}
