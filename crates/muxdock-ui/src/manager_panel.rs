//! Read-only Manager sidebar presentation.
//!
//! The application supplies bounded snapshots and handles navigation;
//! these widgets have no storage or session
//! access and expose no execution or message-processing action.

use iced::widget::{button, column, row, scrollable, text};
use iced::{Element, Length};
use muxdock_core::manager::{GoalId, RunId, TaskId};
use muxdock_core::manager_messages::MessageId;
use muxdock_core::manager_workspace::ManagerId;
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::theme_ext::ToIced;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFilter {
    All,
    PendingInbox,
    UnreceivedOutbox,
    ReceivedOutboxPendingProcessing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Overview,
    Goals,
    Goal(GoalId),
    Tasks {
        goal_id: Option<GoalId>,
    },
    Task {
        task_id: TaskId,
        spec_revision: Option<u64>,
    },
    Runs(TaskId),
    Run(RunId),
    Messages {
        task_id: Option<TaskId>,
        run_id: Option<RunId>,
        filter: MessageFilter,
    },
    Message(MessageId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    ChooseRegistry,
    OpenCreation,
    OpenProjectLinks,
    SelectManager(ManagerId),
    Navigate(Route),
    Back,
    Refresh,
    Next,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerOption {
    pub id: ManagerId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub title: String,
    pub subtitle: String,
    pub route: Route,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTitle {
    Summary,
    Objective,
    Scope,
    Acceptance,
    Input,
    Report,
    Dependencies,
    LinkedProjects,
    NativeManager,
    Message,
    StoredState,
}

impl DetailTitle {
    fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Objective => "Objective",
            Self::Scope => "Scope",
            Self::Acceptance => "Acceptance",
            Self::Input => "Stored input",
            Self::Report => "Stored report",
            Self::Dependencies => "Dependencies",
            Self::LinkedProjects => "Linked projects",
            Self::NativeManager => "Orchestrator native session",
            Self::Message => "Message body",
            Self::StoredState => "Stored state",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailSection {
    pub title: DetailTitle,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotStamp {
    pub configuration_revision: u64,
    pub ledger_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelError {
    Unavailable,
    NotManagerDirectory,
    TooLarge,
    StaleRevision,
    InvalidData,
}

impl PanelError {
    fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "Orchestrator records could not be read.",
            Self::NotManagerDirectory => {
                "No Orchestrator was found in that folder. Use Create Orchestrator for a new one."
            }
            Self::TooLarge => "This Orchestrator view exceeds the size limit.",
            Self::StaleRevision => "Saved state changed. Refresh to start a new page.",
            Self::InvalidData => "Orchestrator records are damaged or unsupported.",
        }
    }
}

/// Directory observation only; existing files are not yet validated Managers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RegistryState {
    #[default]
    Unknown,
    Uncreated,
    Existing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DirectoryOpenState {
    #[default]
    Idle,
    Loading,
    Failed(PanelError),
}

impl DirectoryOpenState {
    #[must_use]
    pub fn is_loading(self) -> bool {
        matches!(self, Self::Loading)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelState {
    pub registry_label: Option<String>,
    pub registry_state: RegistryState,
    pub managers: Vec<ManagerOption>,
    pub selected_manager_id: Option<ManagerId>,
    pub route_label: String,
    pub loading: bool,
    pub error: Option<PanelError>,
    pub directory_open: DirectoryOpenState,
    pub snapshot: Option<SnapshotStamp>,
    pub cards: Vec<Card>,
    pub detail: Vec<DetailSection>,
    pub can_back: bool,
    pub can_next: bool,
    pub keyboard_focus: Option<Action>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentState {
    Loading,
    Error(PanelError),
    ChooseRegistry,
    EmptyRegistry,
    UncreatedRegistry,
    ChooseManager,
    EmptyView,
    Records,
}

impl PanelState {
    fn content_state(&self) -> ContentState {
        if self.loading {
            ContentState::Loading
        } else if let Some(error) = self.error {
            ContentState::Error(error)
        } else if self.registry_label.is_none() {
            ContentState::ChooseRegistry
        } else if self.registry_state == RegistryState::Uncreated {
            ContentState::UncreatedRegistry
        } else if self.managers.is_empty() {
            ContentState::EmptyRegistry
        } else if self.selected_manager_id.is_none() {
            ContentState::ChooseManager
        } else if self.cards.is_empty() && self.detail.is_empty() {
            ContentState::EmptyView
        } else {
            ContentState::Records
        }
    }
}

/// Enabled navigation actions in visual order. Repeated links to the same
/// destination share one keyboard stop; there are no storage-writing actions.
pub fn enabled_actions(state: &PanelState) -> Vec<Action> {
    let mut actions = Vec::new();
    if state.can_back {
        actions.push(Action::Back);
    }
    if state.registry_label.is_some() {
        actions.push(Action::Refresh);
    }
    actions.push(Action::ChooseRegistry);
    if state.directory_open.is_loading() {
        return actions;
    }
    if can_open_creation(state) {
        actions.push(Action::OpenCreation);
    }
    if can_open_links(state) {
        actions.push(Action::OpenProjectLinks);
    }
    actions.extend(
        state
            .managers
            .iter()
            .map(|manager| Action::SelectManager(manager.id.clone())),
    );
    if state.selected_manager_id.is_some() {
        actions.extend(
            navigation_items()
                .into_iter()
                .map(|(_, route)| Action::Navigate(route)),
        );
    }
    if state.content_state() == ContentState::Records {
        for card in &state.cards {
            let action = Action::Navigate(card.route.clone());
            if !actions.contains(&action) {
                actions.push(action);
            }
        }
    }
    if state.can_next && !state.loading && state.error.is_none() {
        actions.push(Action::Next);
    }
    actions
}

fn can_open_creation(state: &PanelState) -> bool {
    state.registry_label.is_some() && !state.loading && state.error.is_none()
}

fn can_open_links(state: &PanelState) -> bool {
    can_open_creation(state) && state.selected_manager_id.is_some() && state.snapshot.is_some()
}

pub fn view<'a, Message: Clone + 'a>(
    state: &'a PanelState,
    on_action: impl Fn(Action) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    // Keep navigation actions in the scrollable body. The sidebar can be as
    // narrow as 180 logical pixels; putting two text buttons in the shared
    // header leaves the second one clipped before the body gets a chance to
    // wrap it. A small action row below the title keeps both labels reachable
    // at every width.
    let actions = row![
        action_button(
            "Back",
            state.can_back.then_some(Action::Back),
            state,
            &on_action,
            theme,
            layout
        ),
        action_button(
            "Refresh",
            state.registry_label.is_some().then_some(Action::Refresh),
            state,
            &on_action,
            theme,
            layout
        ),
    ]
    .spacing(layout.padding_xs())
    .width(Length::Fill)
    .wrap();
    let mut body = column![
        actions,
        action_button(
            "Open Orchestrator directory…",
            Some(Action::ChooseRegistry),
            state,
            &on_action,
            theme,
            layout
        ),
    ]
    .spacing(layout.padding_md())
    .width(Length::Fill);
    if state.registry_label.is_some() {
        body = body.push(
            row![
                action_button(
                    "Create Orchestrator",
                    can_open_creation(state).then_some(Action::OpenCreation),
                    state,
                    &on_action,
                    theme,
                    layout
                ),
                action_button(
                    "Add linked projects",
                    can_open_links(state).then_some(Action::OpenProjectLinks),
                    state,
                    &on_action,
                    theme,
                    layout
                ),
            ]
            .spacing(layout.padding_xs())
            .width(Length::Fill)
            .wrap(),
        );
    }
    if !state.directory_open.is_loading() && !state.managers.is_empty() {
        body = body.push(manager_choices(state, &on_action, theme, layout));
    }
    if !state.directory_open.is_loading() && state.selected_manager_id.is_some() {
        body = body.push(navigation(state, &on_action, theme, layout));
    }
    if let DirectoryOpenState::Failed(error) = state.directory_open {
        body = body.push(body_text(
            tr(error.label()),
            theme.warning.to_iced(),
            layout,
        ));
    }
    body = body.push(content(state, &on_action, theme, layout));
    if state.can_next && !state.loading && state.error.is_none() {
        body = body.push(action_button(
            "Next page",
            Some(Action::Next),
            state,
            &on_action,
            theme,
            layout,
        ));
    }
    let scrolling = scrollable(body.padding(layout.padding_md())).height(Length::Fill);
    crate::panel_chrome::panel_chrome(
        "Orchestrators",
        text("").into(),
        scrolling.into(),
        theme,
        layout,
    )
}

fn manager_choices<'a, Message: Clone + 'a>(
    state: &'a PanelState,
    on_action: &impl Fn(Action) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut choices = column![section_heading("Existing Orchestrators", theme, layout)]
        .spacing(layout.padding_xs())
        .width(Length::Fill);
    if state.snapshot.is_none() {
        choices = choices.push(body_text(
            tr("Select an Orchestrator to verify its saved records."),
            theme.text_muted.to_iced(),
            layout,
        ));
    }
    for manager in &state.managers {
        let selected = state.selected_manager_id.as_ref() == Some(&manager.id);
        let action = Action::SelectManager(manager.id.clone());
        let focused = state.keyboard_focus.as_ref() == Some(&action);
        let mut label = column![body_text(
            &manager.name,
            theme.text_primary.to_iced(),
            layout
        )]
        .spacing(layout.padding_xs());
        if manager.name != manager.id.as_str() {
            label = label.push(body_text(
                manager.id.as_str(),
                theme.text_muted.to_iced(),
                layout,
            ));
        }
        choices = choices.push(
            button(label)
                .on_press(on_action(action))
                .width(Length::Fill)
                .padding(layout.padding_sm())
                .style(button_style(theme, selected, focused, layout)),
        );
    }
    choices.into()
}

fn navigation<'a, Message: Clone + 'a>(
    state: &PanelState,
    on_action: &impl Fn(Action) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    // Row::wrap only knows where to break items when the row receives the
    // available width. Without Fill, it measures at its unconstrained
    // intrinsic width and the final tabs disappear past the right edge of a
    // narrow sidebar.
    let mut items = row![].spacing(layout.padding_xs()).width(Length::Fill);
    for (label, route) in navigation_items() {
        items = items.push(action_button(
            label,
            Some(Action::Navigate(route)),
            state,
            on_action,
            theme,
            layout,
        ));
    }
    items.wrap().into()
}

fn navigation_items() -> [(&'static str, Route); 7] {
    [
        ("Overview", Route::Overview),
        ("Goals", Route::Goals),
        ("Tasks", Route::Tasks { goal_id: None }),
        ("Pending inbox", message_route(MessageFilter::PendingInbox)),
        ("All messages", message_route(MessageFilter::All)),
        (
            "Queued outbox",
            message_route(MessageFilter::UnreceivedOutbox),
        ),
        (
            "Received outbox",
            message_route(MessageFilter::ReceivedOutboxPendingProcessing),
        ),
    ]
}

fn message_route(filter: MessageFilter) -> Route {
    Route::Messages {
        task_id: None,
        run_id: None,
        filter,
    }
}

fn content<'a, Message: Clone + 'a>(
    state: &'a PanelState,
    on_action: &impl Fn(Action) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let content_state = state.content_state();
    let notice = match content_state {
        ContentState::Loading => Some("Loading saved Orchestrator state…"),
        ContentState::Error(error) => Some(error.label()),
        ContentState::ChooseRegistry => Some("Open an existing Orchestrator directory."),
        ContentState::EmptyRegistry => Some("No Orchestrators are registered here."),
        ContentState::UncreatedRegistry => {
            Some("No Orchestrators yet. Create an Orchestrator to begin.")
        }
        ContentState::ChooseManager => Some("Select an Orchestrator to view its saved state."),
        ContentState::EmptyView => Some("No records in this view."),
        ContentState::Records => None,
    };
    let mut body = column![].spacing(layout.padding_md()).width(Length::Fill);
    if matches!(
        content_state,
        ContentState::Records | ContentState::EmptyView
    ) {
        body = body.push(body_text(
            &state.route_label,
            theme.text_primary.to_iced(),
            layout,
        ));
        if let Some(stamp) = state.snapshot {
            let saved = format!(
                "{} · {} {} · {} {}",
                tr("Saved snapshot"),
                tr("Configuration revision"),
                stamp.configuration_revision,
                tr("Ledger revision"),
                stamp.ledger_revision
            );
            body = body.push(
                text(saved)
                    .size(layout.text_size_xs())
                    .color(theme.text_muted.to_iced())
                    .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            );
        }
    }
    if let Some(notice) = notice {
        let color = if matches!(content_state, ContentState::Error(_)) {
            theme.warning.to_iced()
        } else {
            theme.text_muted.to_iced()
        };
        return body.push(body_text(tr(notice), color, layout)).into();
    }
    for card in &state.cards {
        let action = Action::Navigate(card.route.clone());
        let focused = state.keyboard_focus.as_ref() == Some(&action);
        let label = column![
            body_text(&card.title, theme.text_primary.to_iced(), layout),
            body_text(&card.subtitle, theme.text_muted.to_iced(), layout),
        ]
        .spacing(layout.padding_xs());
        body = body.push(
            button(label)
                .on_press(on_action(action))
                .width(Length::Fill)
                .padding(layout.padding_sm())
                .style(button_style(theme, false, focused, layout)),
        );
    }
    for detail in &state.detail {
        body = body.push(
            column![
                section_heading(detail.title.label(), theme, layout),
                body_text(&detail.body, theme.text_primary.to_iced(), layout),
            ]
            .spacing(layout.padding_sm()),
        );
    }
    body.into()
}

fn section_heading<'a, Message: 'a>(
    label: &'static str,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    text(tr(label))
        .size(layout.sidebar_section_header_size())
        .color(theme.text_secondary.to_iced())
        .into()
}

fn body_text<'a, Message: 'a>(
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

fn action_button<'a, Message: Clone + 'a>(
    label: &'static str,
    action: Option<Action>,
    state: &PanelState,
    on_action: &impl Fn(Action) -> Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let focused = action.is_some() && state.keyboard_focus.as_ref() == action.as_ref();
    button(text(tr(label)).size(layout.text_size_sm()))
        .on_press_maybe(action.map(on_action))
        .padding(layout.padding_sm())
        .style(button_style(theme, false, focused, layout))
        .into()
}

pub(crate) fn button_style(
    theme: &ThemeTokens,
    selected: bool,
    focused: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let primary = theme.text_primary.to_iced();
    let disabled = theme.text_disabled.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let selection = theme.selection.to_iced();
    let background = theme.bg_input.to_iced();
    let border = theme.border.to_iced();
    let focus_border = theme.border_focus.to_iced();
    move |_theme, status| button::Style {
        background: Some(
            match status {
                button::Status::Hovered => hover,
                button::Status::Pressed => pressed,
                _ if selected => selection,
                _ => background,
            }
            .into(),
        ),
        text_color: if status == button::Status::Disabled {
            disabled
        } else {
            primary
        },
        border: iced::Border {
            color: if focused { focus_border } else { border },
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..button::Style::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_panel_loading_and_errors_hide_previous_snapshot_content() {
        let mut state = PanelState {
            loading: true,
            error: Some(PanelError::Unavailable),
            cards: vec![Card {
                title: "old Orchestrator data".into(),
                subtitle: String::new(),
                route: Route::Overview,
            }],
            snapshot: Some(SnapshotStamp {
                configuration_revision: 1,
                ledger_revision: 4,
            }),
            ..PanelState::default()
        };
        assert_eq!(state.content_state(), ContentState::Loading);
        state.loading = false;
        assert_eq!(
            state.content_state(),
            ContentState::Error(PanelError::Unavailable)
        );
        state.error = None;
        assert_eq!(state.content_state(), ContentState::ChooseRegistry);
    }

    #[test]
    fn manager_panel_keyboard_actions_exclude_hidden_results_and_duplicate_destinations()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = ManagerId::new("manager-keyboard".into())?;
        let run = Action::Navigate(Route::Run(RunId("original-run".into())));
        let mut state = PanelState {
            registry_label: Some("existing registry".into()),
            managers: vec![ManagerOption {
                id: id.clone(),
                name: "example".into(),
            }],
            selected_manager_id: Some(id),
            cards: vec![
                Card {
                    title: "Overview shortcut".into(),
                    subtitle: String::new(),
                    route: Route::Overview,
                },
                Card {
                    title: "Original Run".into(),
                    subtitle: String::new(),
                    route: Route::Run(RunId("original-run".into())),
                },
            ],
            can_next: true,
            can_back: true,
            ..PanelState::default()
        };
        let actions = enabled_actions(&state);
        assert_eq!(actions.first(), Some(&Action::Back));
        assert_eq!(actions.last(), Some(&Action::Next));
        assert!(actions.contains(&Action::Refresh));
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == Action::Navigate(Route::Overview))
                .count(),
            1
        );
        assert!(actions.contains(&run));
        state.loading = true;
        let loading = enabled_actions(&state);
        assert!(!loading.contains(&run) && !loading.contains(&Action::Next));
        assert!(loading.contains(&Action::ChooseRegistry));
        state.loading = false;
        state.error = Some(PanelError::StaleRevision);
        let failed = enabled_actions(&state);
        assert!(!failed.contains(&run) && !failed.contains(&Action::Next));
        Ok(())
    }

    #[test]
    fn manager_panel_empty_registry_is_distinct_from_an_empty_selected_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = PanelState {
            registry_label: Some("existing registry".into()),
            ..PanelState::default()
        };
        assert_eq!(state.content_state(), ContentState::EmptyRegistry);
        let id = ManagerId::new("manager-example".into())?;
        state.managers.push(ManagerOption {
            id: id.clone(),
            name: "example".into(),
        });
        assert_eq!(state.content_state(), ContentState::ChooseManager);
        state.selected_manager_id = Some(id);
        assert_eq!(state.content_state(), ContentState::EmptyView);
        state.error = Some(PanelError::InvalidData);
        assert_eq!(
            state.content_state(),
            ContentState::Error(PanelError::InvalidData)
        );
        Ok(())
    }
    #[test]
    fn manager_panel_setup_openers_require_selected_scope_and_valid_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = PanelState::default();
        assert!(!enabled_actions(&state).contains(&Action::OpenCreation));
        state.registry_label = Some("existing registry".into());
        assert!(enabled_actions(&state).contains(&Action::OpenCreation));
        assert!(!enabled_actions(&state).contains(&Action::OpenProjectLinks));
        state.selected_manager_id = Some(ManagerId::new("manager-existing".into())?);
        assert!(!enabled_actions(&state).contains(&Action::OpenProjectLinks));
        state.snapshot = Some(SnapshotStamp {
            configuration_revision: 1,
            ledger_revision: 2,
        });
        assert!(enabled_actions(&state).contains(&Action::OpenProjectLinks));
        state.loading = true;
        assert!(!enabled_actions(&state).contains(&Action::OpenCreation));
        assert!(!enabled_actions(&state).contains(&Action::OpenProjectLinks));
        state.loading = false;
        state.error = Some(PanelError::InvalidData);
        assert!(!enabled_actions(&state).contains(&Action::OpenProjectLinks));
        Ok(())
    }
}

#[cfg(test)]
mod uncreated_registry_tests {
    use super::*;

    #[test]
    fn manager_panel_observed_absence_allows_create_but_never_claims_existing_records() {
        let mut state = PanelState {
            registry_label: Some("prospective registry".into()),
            registry_state: RegistryState::Uncreated,
            ..PanelState::default()
        };
        assert_eq!(state.content_state(), ContentState::UncreatedRegistry);
        assert!(enabled_actions(&state).contains(&Action::OpenCreation));
        assert!(!enabled_actions(&state).contains(&Action::OpenProjectLinks));
        state.error = Some(PanelError::Unavailable);
        assert_eq!(
            state.content_state(),
            ContentState::Error(PanelError::Unavailable)
        );
        assert!(!enabled_actions(&state).contains(&Action::OpenCreation));
    }
}
