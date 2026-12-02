//! Explicit Manager setup forms inside the existing sidebar.
//!
//! The host owns validation, persistence and frozen retry identity;
//! this module only presents
//! editable fields and emits bounded user intentions.

use std::path::Path;

use iced::widget::{button, column, row, scrollable, text};
use iced::{Element, Length};
use muxdock_core::manager::Agent;
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::manager_panel::button_style;
use crate::standard_text_edit::text_input;
use crate::theme_ext::ToIced;

pub const NAME_INPUT_ID: &str = "manager-setup-name";
pub const WORKSPACE_INPUT_ID: &str = "manager-setup-workspace";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Create,
    AddProjects,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Loading,
    Editing,
    Saving,
    FailedUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Back,
    FocusPanel,
    SetName(String),
    SetWorkspace(String),
    BrowseWorkspace,
    SelectAgent(Agent),
    ToggleProject(String),
    ReloadCatalog,
    Save,
    RetryFrozen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupError {
    UnreadyCatalog,
    InvalidInput,
    DirectoryOverlapsStorage,
    Conflict,
    Unavailable,
    Busy,
    TooLarge,
    ScopeChanged,
}

impl SetupError {
    fn label(self) -> &'static str {
        match self {
            Self::UnreadyCatalog => "Save existing projects in Projects before linking them.",
            Self::InvalidInput => "Check the Orchestrator name, directory and selected projects.",
            Self::DirectoryOverlapsStorage => {
                "The Orchestrator directory overlaps application storage. Choose a different Orchestrator folder."
            }
            Self::Conflict => {
                "Saved Orchestrator setup changed. Reload before making another change."
            }
            Self::Unavailable => "Orchestrator setup storage is unavailable.",
            Self::Busy => "Another writer is saving Orchestrator data. Retry the same request.",
            Self::TooLarge => "Orchestrator setup exceeds the size limit.",
            Self::ScopeChanged => "The selected Orchestrator data location changed.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOption {
    pub id: String,
    pub name: String,
    pub location: String,
    pub linked: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// Display only. The host retains the actual frozen registry scope.
    pub registry_label: Option<String>,
    pub mode: Mode,
    pub stage: Stage,
    pub name: String,
    pub workspace: String,
    pub preferred_agent: Agent,
    pub catalog_label: Option<String>,
    /// True only after the host verified the saved application project catalog.
    pub catalog_ready: bool,
    pub projects: Vec<ProjectOption>,
    pub error: Option<SetupError>,
    pub keyboard_focus: Option<Action>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            registry_label: None,
            mode: Mode::Create,
            stage: Stage::Editing,
            name: String::new(),
            workspace: String::new(),
            preferred_agent: Agent::Codex,
            catalog_label: None,
            catalog_ready: false,
            projects: Vec::new(),
            error: None,
            keyboard_focus: None,
        }
    }
}

impl State {
    pub fn can_edit(&self) -> bool {
        self.stage == Stage::Editing
    }

    /// Presentation gating only. The host revalidates every field under its
    /// storage locks; this never proves a directory or catalog is trusted.
    pub fn can_save(&self) -> bool {
        if !self.can_edit()
            || matches!(
                self.error,
                Some(SetupError::Conflict | SetupError::TooLarge | SetupError::ScopeChanged)
            )
        {
            return false;
        }
        let selected = self
            .projects
            .iter()
            .any(|project| !project.linked && project.selected);
        match self.mode {
            Mode::Create => {
                !self.name.trim().is_empty()
                    && Path::new(&self.workspace).is_absolute()
                    && (!selected || self.catalog_ready)
            }
            Mode::AddProjects => self.catalog_ready && selected,
        }
    }
}

/// Non-text controls in visual order, for the host's explicit sidebar focus.
/// Text fields participate in iced's standard text-input focus operations.
pub fn enabled_actions(state: &State) -> Vec<Action> {
    if state.stage == Stage::Saving {
        return Vec::new();
    }
    let mut actions = vec![Action::Back];
    if state.stage == Stage::FailedUnknown {
        actions.push(Action::RetryFrozen);
        return actions;
    }
    if !state.can_edit() {
        return actions;
    }
    if state.mode == Mode::Create {
        actions.push(Action::BrowseWorkspace);
        actions.extend([Agent::ClaudeCode, Agent::Codex, Agent::OpenCode].map(Action::SelectAgent));
    }
    actions.push(Action::ReloadCatalog);
    if state.catalog_ready {
        actions.extend(
            state
                .projects
                .iter()
                .filter(|project| !project.linked)
                .map(|project| Action::ToggleProject(project.id.clone())),
        );
    }
    if state.can_save() {
        actions.push(Action::Save);
    }
    actions
}

pub fn view<'a, Message: Clone + 'a>(
    state: &'a State,
    on_action: impl Fn(Action) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let actions = setup_button("Back", Action::Back, state, &on_action, theme, layout);
    let title = match state.mode {
        Mode::Create => "Create Orchestrator",
        Mode::AddProjects => "Add linked projects",
    };
    let mut body = column![].spacing(layout.padding_md()).width(Length::Fill);
    if state.mode == Mode::Create {
        body = body.push(create_fields(state, on_action.clone(), theme, layout));
    } else {
        body = body.push(
            column![
                paragraph(&state.name, theme.text_primary.to_iced(), layout),
                paragraph(&state.workspace, theme.text_muted.to_iced(), layout),
                paragraph(
                    tr("Existing project links are preserved."),
                    theme.text_muted.to_iced(),
                    layout
                ),
            ]
            .spacing(layout.padding_sm()),
        );
    }
    body = body.push(project_choices(state, &on_action, theme, layout));
    if let Some(error) = state.error {
        body = body.push(paragraph(
            tr(error.label()),
            theme.warning.to_iced(),
            layout,
        ));
    }
    body = body.push(save_controls(state, &on_action, theme, layout));
    let scroll = scrollable(body.padding(layout.padding_md())).height(Length::Fill);
    let panel = crate::panel_chrome::panel_chrome(title, actions, scroll.into(), theme, layout);
    crate::manager_setup_focus::wrap(panel, on_action(Action::FocusPanel))
}

fn create_fields<'a, Message: Clone + 'a>(
    state: &'a State,
    on_action: impl Fn(Action) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut name = text_input(tr("Orchestrator name"), &state.name)
        .id(NAME_INPUT_ID)
        .padding(layout.padding_sm())
        .size(layout.text_size_sm())
        .width(Length::Fill)
        .style(input_style(theme, layout));
    let mut directory = text_input(tr("Orchestrator directory"), &state.workspace)
        .id(WORKSPACE_INPUT_ID)
        .padding(layout.padding_sm())
        .size(layout.text_size_sm())
        .width(Length::Fill)
        .style(input_style(theme, layout));
    if state.can_edit() {
        let name_action = on_action.clone();
        name = name.on_input(move |value| name_action(Action::SetName(value)));
        let directory_action = on_action.clone();
        directory = directory.on_input(move |value| directory_action(Action::SetWorkspace(value)));
        if state.can_save() {
            name = name.on_submit(on_action(Action::Save));
            directory = directory.on_submit(on_action(Action::Save));
        }
    }
    let mut agents = row![].spacing(layout.padding_xs());
    for (label, agent) in [
        ("Claude Code", Agent::ClaudeCode),
        ("Codex", Agent::Codex),
        ("OpenCode", Agent::OpenCode),
    ] {
        agents = agents.push(setup_button(
            label,
            Action::SelectAgent(agent),
            state,
            &on_action,
            theme,
            layout,
        ));
    }
    column![
        heading("Orchestrator name", theme, layout),
        name,
        heading("Orchestrator directory", theme, layout),
        directory,
        setup_button(
            "Browse…",
            Action::BrowseWorkspace,
            state,
            &on_action,
            theme,
            layout
        ),
        heading("Preferred Agent", theme, layout),
        agents.wrap(),
    ]
    .spacing(layout.padding_sm())
    .width(Length::Fill)
    .into()
}

fn project_choices<'a, Message: Clone + 'a>(
    state: &'a State,
    on_action: &impl Fn(Action) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let controls = row![setup_button(
        "Reload catalog",
        Action::ReloadCatalog,
        state,
        on_action,
        theme,
        layout
    ),]
    .spacing(layout.padding_xs())
    .wrap();
    let mut body = column![heading("Existing projects", theme, layout), controls]
        .spacing(layout.padding_sm())
        .width(Length::Fill);
    if let Some(label) = &state.catalog_label {
        body = body.push(paragraph(label, theme.text_muted.to_iced(), layout));
    }
    if !state.catalog_ready {
        body = body.push(paragraph(
            tr("Save projects in Projects, then reload this list to link them."),
            theme.text_muted.to_iced(),
            layout,
        ));
    } else if state.projects.is_empty() {
        body = body.push(paragraph(
            tr("This project catalog contains no projects."),
            theme.text_muted.to_iced(),
            layout,
        ));
    }
    for project in &state.projects {
        if project.linked {
            body = body.push(
                column![
                    paragraph(&project.name, theme.text_primary.to_iced(), layout),
                    paragraph(tr("Already linked"), theme.text_muted.to_iced(), layout),
                    paragraph(&project.location, theme.text_muted.to_iced(), layout),
                ]
                .spacing(layout.padding_xs()),
            );
        } else if state.catalog_ready {
            let action = Action::ToggleProject(project.id.clone());
            let focused = state.keyboard_focus.as_ref() == Some(&action);
            let enabled = state.can_edit();
            let label = column![
                text(format!(
                    "{} {}",
                    if project.selected { "☑" } else { "☐" },
                    project.name
                ))
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced())
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                paragraph(&project.id, theme.text_muted.to_iced(), layout),
                paragraph(&project.location, theme.text_muted.to_iced(), layout),
            ]
            .spacing(layout.padding_xs());
            body = body.push(
                button(label)
                    .on_press_maybe(enabled.then(|| on_action(action)))
                    .width(Length::Fill)
                    .padding(layout.padding_sm())
                    .style(button_style(theme, project.selected, focused, layout)),
            );
        }
    }
    body.into()
}

fn save_controls<'a, Message: Clone + 'a>(
    state: &State,
    on_action: &impl Fn(Action) -> Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    match state.stage {
        Stage::Loading => paragraph(
            tr("Loading Orchestrator setup…"),
            theme.text_muted.to_iced(),
            layout,
        ),
        Stage::Saving => paragraph(
            tr("Saving Orchestrator setup…"),
            theme.text_muted.to_iced(),
            layout,
        ),
        Stage::FailedUnknown => column![
            paragraph(
                tr("The save result is unknown. Retry uses the same request."),
                theme.warning.to_iced(),
                layout
            ),
            setup_button(
                "Retry same request",
                Action::RetryFrozen,
                state,
                on_action,
                theme,
                layout
            ),
        ]
        .spacing(layout.padding_sm())
        .into(),
        Stage::Editing => setup_button(
            match state.mode {
                Mode::Create => "Create Orchestrator",
                Mode::AddProjects => "Add selected projects",
            },
            Action::Save,
            state,
            on_action,
            theme,
            layout,
        ),
    }
}

fn action_enabled(state: &State, action: &Action) -> bool {
    if state.stage == Stage::Saving {
        return false;
    }
    if matches!(action, Action::Back) {
        return true;
    }
    if state.stage == Stage::FailedUnknown {
        return matches!(action, Action::RetryFrozen);
    }
    if !state.can_edit() {
        return false;
    }
    match action {
        Action::BrowseWorkspace | Action::SelectAgent(_) => state.mode == Mode::Create,
        Action::ReloadCatalog => true,
        Action::ToggleProject(id) => {
            state.catalog_ready
                && state
                    .projects
                    .iter()
                    .any(|project| &project.id == id && !project.linked)
        }
        Action::Save => state.can_save(),
        _ => false,
    }
}

fn setup_button<'a, Message: Clone + 'a>(
    label: &'static str,
    action: Action,
    state: &State,
    on_action: &impl Fn(Action) -> Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let enabled = action_enabled(state, &action);
    let focused = state.keyboard_focus.as_ref() == Some(&action);
    let selected = matches!(&action, Action::SelectAgent(agent) if *agent == state.preferred_agent);
    button(text(tr(label)).size(layout.text_size_sm()))
        .on_press_maybe(enabled.then(|| on_action(action)))
        .padding(layout.padding_sm())
        .style(button_style(theme, selected, focused, layout))
        .into()
}

fn heading<'a, Message: 'a>(
    label: &'static str,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    paragraph(tr(label), theme.text_secondary.to_iced(), layout)
}

fn paragraph<'a, Message: 'a>(
    value: &'a str,
    color: iced::Color,
    layout: LayoutScale,
) -> Element<'a, Message> {
    text(value)
        .size(layout.text_size_sm())
        .color(color)
        .width(Length::Fill)
        .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
        .into()
}

fn input_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, iced::widget::text_input::Status) -> iced::widget::text_input::Style + 'static
{
    let background = theme.bg_input.to_iced();
    let border = theme.border_subtle.to_iced();
    let focus = theme.border_focus.to_iced();
    let value = theme.text_primary.to_iced();
    let placeholder = theme.text_muted.to_iced();
    let selection = theme.selection.to_iced();
    move |_theme, status| iced::widget::text_input::Style {
        background: background.into(),
        border: iced::Border {
            color: if matches!(status, iced::widget::text_input::Status::Focused { .. }) {
                focus
            } else {
                border
            },
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        icon: value,
        placeholder,
        value,
        selection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_project(linked: bool) -> ProjectOption {
        ProjectOption {
            id: "project-one".into(),
            name: "Existing project".into(),
            location: "Local project".into(),
            linked,
            selected: true,
        }
    }

    #[test]
    fn manager_setup_saving_and_unknown_result_do_not_enable_new_save_or_edits() {
        let mut state = State {
            stage: Stage::Saving,
            catalog_ready: true,
            projects: vec![selected_project(false)],
            ..State::default()
        };
        assert!(!state.can_edit() && !state.can_save());
        assert!(enabled_actions(&state).is_empty());
        state.stage = Stage::FailedUnknown;
        assert!(!state.can_edit() && !state.can_save());
        assert_eq!(enabled_actions(&state), [Action::Back, Action::RetryFrozen]);
    }

    #[test]
    fn manager_setup_add_projects_never_emits_toggle_for_existing_links() {
        let mut state = State {
            mode: Mode::AddProjects,
            catalog_ready: true,
            projects: vec![selected_project(true)],
            ..State::default()
        };
        assert!(!state.can_save());
        assert!(
            !enabled_actions(&state)
                .iter()
                .any(|action| matches!(action, Action::ToggleProject(_) | Action::SelectAgent(_)))
        );
        state.projects.push(ProjectOption {
            id: "new-link".into(),
            ..selected_project(false)
        });
        assert!(state.can_save());
        assert!(enabled_actions(&state).contains(&Action::ToggleProject("new-link".into())));
        state.catalog_ready = false;
        assert!(!state.can_save());
        assert!(
            !enabled_actions(&state)
                .iter()
                .any(|action| matches!(action, Action::ToggleProject(_)))
        );
    }
    #[test]
    fn manager_setup_creation_without_links_does_not_require_a_catalog() {
        let mut state = State {
            name: "New Orchestrator".into(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            ..State::default()
        };
        assert!(state.can_save());
        state.projects.push(selected_project(false));
        state.catalog_label = Some("unverified source label".into());
        assert!(!state.can_save());
        state.catalog_ready = true;
        assert!(state.can_save());
        for error in [
            SetupError::Conflict,
            SetupError::TooLarge,
            SetupError::ScopeChanged,
        ] {
            state.error = Some(error);
            assert!(!state.can_save());
            assert!(!enabled_actions(&state).contains(&Action::Save));
        }
        state.error = Some(SetupError::InvalidInput);
        assert!(state.can_save());
        state.workspace = "relative-management-directory".into();
        assert!(!state.can_save());
    }

    #[test]
    fn manager_setup_project_keyboard_identity_survives_selection_changes() {
        let mut state = State {
            mode: Mode::AddProjects,
            catalog_ready: true,
            projects: vec![selected_project(false)],
            ..State::default()
        };
        let action = Action::ToggleProject("project-one".into());
        state.keyboard_focus = Some(action.clone());
        assert!(enabled_actions(&state).contains(&action));
        state.projects[0].selected = false;
        assert!(enabled_actions(&state).contains(&action));
        assert_eq!(state.keyboard_focus, Some(action));
        assert!(!state.can_save());
    }
}
