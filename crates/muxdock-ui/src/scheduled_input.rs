//! Scheduled Agent input dialog and inventory overlay.

use iced::widget::{
    button, checkbox, column, container, pick_list, row, rule, scrollable, text, text_editor,
    tooltip,
};
use iced::{Element, Length};
use muxdock_core::project_view::AgentTool;
use muxdock_core::scheduled_input::{ScheduledInput, ScheduledInputState, ScheduledProject};
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell_with_padding};
use crate::standard_text_edit::{text_editor as standard_text_editor, text_input};
use crate::style::{danger_icon_button_style, icon_button_style, with_alpha};
use crate::theme_ext::ToIced;

pub const SCHEDULED_INPUT_EDITOR_ID: &str = "scheduled-input-editor";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeMode {
    Delay,
    AtTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleFrequency {
    Once,
    Repeat,
}

/// When a repeating plan stops by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatEnd {
    /// Until the user pauses or stops it.
    Never,
    /// After a number of successful sends.
    AfterCount,
    /// No sends after a local date and time.
    AtTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayUnit {
    Minutes,
    Hours,
}

impl std::fmt::Display for DelayUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(match self {
            Self::Minutes => "Minutes",
            Self::Hours => "Hours",
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CalendarDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeField {
    Delay,
    /// Hour/minute and the date actions edit the one-shot time while
    /// `Once` is selected and the repeat end time while `Repeat` is.
    Hour,
    Minute,
    Interval,
    Count,
}

#[derive(Debug, Clone)]
pub enum TimeAction {
    Frequency(ScheduleFrequency),
    RepeatImmediately(bool),
    RepeatPreset(u32),
    RepeatEnd(RepeatEnd),
    Mode(TimeMode),
    Unit(DelayUnit),
    Draft(TimeField, String),
    Step(TimeField, i32),
    DelayPreset(u32),
    TomorrowAtTwo,
    Today,
    Tomorrow,
    ToggleCalendar,
    ShiftMonth(i32),
    SelectDate(CalendarDate),
}

pub struct CalendarView {
    pub month_label: String,
    /// Monday-first grid; `None` is padding before the first day of the month.
    pub days: Vec<Option<CalendarDate>>,
    pub selected: CalendarDate,
    pub today: CalendarDate,
}

pub struct ScheduleTimeView {
    pub frequency: ScheduleFrequency,
    pub repeat_interval: String,
    pub repeat_unit: DelayUnit,
    pub repeat_immediately: bool,
    pub repeat_end: RepeatEnd,
    pub repeat_count: String,
    /// Footer line describing where a bounded plan ends.
    pub repeat_end_summary: Option<String>,
    pub mode: TimeMode,
    pub delay: String,
    pub unit: DelayUnit,
    /// Date/time fields of the active draft: the one-shot time for `Once`,
    /// the end time for `Repeat`.
    pub date_label: String,
    pub date: CalendarDate,
    pub tomorrow: CalendarDate,
    pub hour: String,
    pub minute: String,
    pub calendar: Option<CalendarView>,
    pub resolved_label: Option<String>,
    pub error: Option<String>,
}

impl ScheduleTimeView {
    /// Presets reflect the editable fields, including equivalent hour/minute delays.
    #[must_use]
    pub fn is_preset_selected(&self, action: &TimeAction) -> bool {
        match action {
            TimeAction::RepeatPreset(minutes) if self.frequency == ScheduleFrequency::Repeat => {
                self.repeat_interval
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .and_then(|value| {
                        value.checked_mul(if self.repeat_unit == DelayUnit::Hours {
                            60
                        } else {
                            1
                        })
                    })
                    == Some(*minutes)
            }
            TimeAction::DelayPreset(minutes)
                if self.frequency == ScheduleFrequency::Once && self.mode == TimeMode::Delay =>
            {
                self.delay.trim().parse::<u32>().ok().and_then(|value| {
                    value.checked_mul(if self.unit == DelayUnit::Hours { 60 } else { 1 })
                }) == Some(*minutes)
            }
            TimeAction::TomorrowAtTwo
                if self.frequency == ScheduleFrequency::Once && self.mode == TimeMode::AtTime =>
            {
                // Calendar dates are projected by the form; a year/month boundary
                // must not be approximated by incrementing the day number.
                self.date == self.tomorrow
                    && self.hour.trim().parse::<u32>() == Ok(2)
                    && self.minute.trim().parse::<u32>() == Ok(0)
            }
            _ => false,
        }
    }
}

#[allow(clippy::struct_excessive_bools)] // Independent per-row display flags.
pub struct ScheduledInventoryRow {
    pub schedule: ScheduledInput,
    pub project: Option<ScheduledProject>,
    pub time_label: String,
    pub has_open_session: bool,
    pub can_open_session: bool,
    pub can_retry_original: bool,
    pub last_sent_label: Option<String>,
    /// Local end time of a plan bounded by time.
    pub repeat_until_label: Option<String>,
    /// The task can still be changed and its session is open (ADR-0251).
    pub can_edit: bool,
    /// A task on a Live Share tab: its project lives on the sharing
    /// computer, so there is nothing to open here.
    pub live_share: bool,
}

/// One task the schedule dialog lists for its session (ADR-0251).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingScheduleRow {
    pub id: String,
    pub preview: String,
    /// When it sends next and how often, already translated.
    pub detail: String,
    /// The dialog is editing this one.
    pub editing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledResumeTarget {
    pub session_idx: usize,
    pub session_token: String,
    pub label: String,
}

impl std::fmt::Display for ScheduledResumeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

pub struct ScheduledInventoryView {
    pub rows: Vec<ScheduledInventoryRow>,
    pub error: Option<String>,
    pub resume_targets: Vec<ScheduledResumeTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectTool(AgentTool);

impl std::fmt::Display for ProjectTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.display_name())
    }
}

// The header and delivery summary stay visible while the form scrolls.
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::fn_params_excessive_bools
)]
pub fn scheduled_input_dialog<'a, Message: Clone + 'a>(
    target_label: &str,
    tool_label: &str,
    project: Option<&ScheduledProject>,
    content: &'a text_editor::Content,
    time: &ScheduleTimeView,
    can_schedule: bool,
    submit: bool,
    wait_for_ready: bool,
    error: Option<&str>,
    on_text_action: impl Fn(text_editor::Action) -> Message + 'a,
    on_time_action: impl Fn(TimeAction) -> Message + Clone + 'a,
    on_continue: Message,
    on_submit_changed: impl Fn(bool) -> Message + 'a,
    on_wait_changed: impl Fn(bool) -> Message + 'a,
    on_create: Message,
    on_cancel: Message,
    editing: bool,
    existing: &[ExistingScheduleRow],
    on_edit: impl Fn(String) -> Message + 'a,
    on_stop: impl Fn(String) -> Message + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let editor = standard_text_editor(content)
        .id(SCHEDULED_INPUT_EDITOR_ID)
        .placeholder(tr("Enter the instruction to send to this Agent"))
        .size(layout.scale(13.0))
        .wrapping(iced::advanced::text::Wrapping::WordOrGlyph)
        .on_action(on_text_action)
        .height(Length::Fixed(layout.scale(96.0)))
        .padding(layout.padding_lg())
        .style(move |_t, status| text_editor::Style {
            background: iced::Background::Color(theme.bg_input.to_iced()),
            border: iced::Border {
                color: if matches!(status, text_editor::Status::Focused { .. }) {
                    theme.border_focus.to_iced()
                } else {
                    theme.border.to_iced()
                },
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            placeholder: theme.text_muted.to_iced(),
            value: theme.text_primary.to_iced(),
            // Iced paints the selection over editor glyphs; opaque light-theme
            // selection colors must keep the selected instruction readable.
            selection: with_alpha(theme.selection, 0.35).to_iced(),
        });
    let input = column![
        row![
            section_heading("1", "Input", theme, layout),
            container(text("")).width(Length::Fill),
            button(text(tr("Use continue")).size(layout.text_size_md()))
                .padding([layout.padding_sm(), layout.padding_md()])
                .style(icon_button_style(theme, false, layout))
                .on_press(on_continue),
        ]
        .align_y(iced::Alignment::Center),
        editor,
    ]
    .spacing(layout.padding_md());

    let preset = |label: &'static str, action: TimeAction| {
        let selected = time.is_preset_selected(&action);
        button(text(tr(label)).size(layout.text_size_md()))
            .width(Length::FillPortion(1))
            .padding([layout.padding_md(), layout.padding_sm()])
            .style(choice_style(theme, selected, layout))
            .on_press(on_time_action.clone()(action))
    };
    let presets = row![
        preset("10 min", TimeAction::DelayPreset(10)),
        preset("30 min", TimeAction::DelayPreset(30)),
        preset("1 hour", TimeAction::DelayPreset(60)),
        preset("Tomorrow 02:00", TimeAction::TomorrowAtTwo),
    ]
    .spacing(layout.padding_md());
    let mode = |label: &'static str, mode: TimeMode| {
        button(text(tr(label)).size(layout.scale(12.0)))
            .width(Length::FillPortion(1))
            .padding(layout.padding_md())
            .style(choice_style(theme, time.mode == mode, layout))
            .on_press(on_time_action.clone()(TimeAction::Mode(mode)))
    };
    let timing: Element<'a, Message> = match time.mode {
        TimeMode::Delay => {
            let unit_action = on_time_action.clone();
            row![
                time_stepper(
                    &time.delay,
                    TimeField::Delay,
                    on_time_action.clone(),
                    theme,
                    layout
                ),
                pick_list(
                    [DelayUnit::Minutes, DelayUnit::Hours],
                    Some(time.unit),
                    move |unit| { unit_action(TimeAction::Unit(unit)) }
                )
                .text_size(layout.scale(12.0))
                .padding(layout.padding_md()),
                text(tr("from now"))
                    .size(layout.scale(12.0))
                    .color(theme.text_secondary.to_iced()),
            ]
            .spacing(layout.padding_md())
            .align_y(iced::Alignment::Center)
            .into()
        }
        TimeMode::AtTime => date_time_fields(time, on_time_action.clone(), theme, layout),
    };
    let frequency = |label: &'static str, value: ScheduleFrequency| {
        button(text(tr(label)).size(layout.scale(12.0)))
            .width(Length::FillPortion(1))
            .padding(layout.padding_md())
            .style(choice_style(theme, time.frequency == value, layout))
            .on_press(on_time_action.clone()(TimeAction::Frequency(value)))
    };
    let mut when = column![
        row![
            section_heading("2", "When", theme, layout),
            container(text("")).width(Length::Fill),
            container(
                row![
                    frequency("Once", ScheduleFrequency::Once),
                    frequency("Repeat", ScheduleFrequency::Repeat)
                ]
                .spacing(layout.padding_md())
            )
            .width(layout.scale(200.0)),
        ]
        .align_y(iced::Alignment::Center),
    ]
    .spacing(layout.padding_md());
    if time.frequency == ScheduleFrequency::Once {
        when = when
            .push(
                row![
                    mode("After a delay", TimeMode::Delay),
                    mode("At a specific time", TimeMode::AtTime)
                ]
                .spacing(layout.padding_md()),
            )
            .push(presets)
            .push(timing);
    } else {
        let unit_action = on_time_action.clone();
        let immediate_action = on_time_action.clone();
        let end_choice = |label: &'static str, value: RepeatEnd| {
            button(text(tr(label)).size(layout.text_size_md()))
                .width(Length::FillPortion(1))
                .padding([layout.padding_md(), layout.padding_sm()])
                .style(choice_style(theme, time.repeat_end == value, layout))
                .on_press(on_time_action.clone()(TimeAction::RepeatEnd(value)))
        };
        let mut ends = column![
            row![
                text(tr("Ends"))
                    .size(layout.scale(12.0))
                    .color(theme.text_secondary.to_iced()),
                row![
                    end_choice("Never", RepeatEnd::Never),
                    end_choice("After a number of sends", RepeatEnd::AfterCount),
                    end_choice("At a set time", RepeatEnd::AtTime),
                ]
                .spacing(layout.padding_md())
                .width(Length::Fill),
            ]
            .spacing(layout.padding_md())
            .align_y(iced::Alignment::Center),
        ]
        .spacing(layout.padding_md());
        match time.repeat_end {
            RepeatEnd::Never => {}
            RepeatEnd::AfterCount => {
                ends = ends.push(
                    row![
                        text(tr("Stop after"))
                            .size(layout.scale(12.0))
                            .color(theme.text_secondary.to_iced()),
                        time_stepper(
                            &time.repeat_count,
                            TimeField::Count,
                            on_time_action.clone(),
                            theme,
                            layout
                        ),
                        text(tr("successful sends"))
                            .size(layout.scale(12.0))
                            .color(theme.text_secondary.to_iced()),
                    ]
                    .spacing(layout.padding_md())
                    .align_y(iced::Alignment::Center),
                );
            }
            RepeatEnd::AtTime => {
                ends = ends.push(date_time_fields(
                    time,
                    on_time_action.clone(),
                    theme,
                    layout,
                ));
            }
        }
        when = when
            .push(
                row![
                    preset("1 hour interval", TimeAction::RepeatPreset(60)),
                    preset("3 hours", TimeAction::RepeatPreset(180)),
                    preset("6 hours", TimeAction::RepeatPreset(360)),
                    preset("24 hours", TimeAction::RepeatPreset(1440)),
                ]
                .spacing(layout.padding_md()),
            )
            .push(
                row![
                    text(tr("Every"))
                        .size(layout.scale(12.0))
                        .color(theme.text_secondary.to_iced()),
                    time_stepper(
                        &time.repeat_interval,
                        TimeField::Interval,
                        on_time_action.clone(),
                        theme,
                        layout
                    ),
                    pick_list(
                        [DelayUnit::Minutes, DelayUnit::Hours],
                        Some(time.repeat_unit),
                        move |unit| unit_action(TimeAction::Unit(unit))
                    )
                    .text_size(layout.scale(12.0))
                    .padding(layout.padding_md()),
                ]
                .spacing(layout.padding_md())
                .align_y(iced::Alignment::Center),
            )
            .push(
                checkbox(time.repeat_immediately)
                    .label(tr("Send once immediately after creation"))
                    .size(layout.scale(16.0))
                    .spacing(layout.padding_md())
                    .text_size(layout.scale(12.0))
                    .on_toggle(move |value| immediate_action(TimeAction::RepeatImmediately(value))),
            )
            .push(ends)
            .push(
                text(tr(match time.repeat_end {
                    RepeatEnd::Never => "Repeats at a fixed interval until you pause or stop it.",
                    RepeatEnd::AfterCount => {
                        "The plan ends after the last send. Skipped rounds do not count."
                    }
                    RepeatEnd::AtTime => {
                        "Nothing is sent after the end time; the plan then ends by itself."
                    }
                }))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
            );
    }
    if let Some(message) = &time.error {
        when = when.push(
            text(tr_owned(message.clone()))
                .size(layout.scale(12.0))
                .color(theme.error.to_iced()),
        );
    }
    let send_choice = |title: &'static str, description: &'static str, selected, message| {
        button(
            column![
                text(tr(title)).size(layout.scale(12.0)),
                text(tr(description))
                    .size(layout.text_size_md())
                    .color(theme.text_secondary.to_iced()),
            ]
            .spacing(layout.padding_sm()),
        )
        .width(Length::FillPortion(1))
        .padding(layout.padding_md())
        .style(choice_style(theme, selected, layout))
        .on_press(message)
    };
    let behavior = column![
        section_heading("3", "Send behavior", theme, layout),
        row![
            send_choice(
                "Send and run",
                "Insert text, then press Enter",
                submit,
                on_submit_changed(true)
            ),
            send_choice(
                "Insert only",
                "Leave the text for review",
                !submit,
                on_submit_changed(false)
            ),
        ]
        .spacing(layout.padding_md()),
        checkbox(wait_for_ready)
            .label(tr("Wait until Agent is waiting"))
            .size(layout.scale(16.0))
            .spacing(layout.padding_md())
            .on_toggle(on_wait_changed)
            .text_size(layout.scale(12.0)),
        text(tr(if wait_for_ready {
            if time.frequency == ScheduleFrequency::Repeat {
                "If the Agent stays busy, skip this round after 30 minutes or before the next round."
            } else { "If the Agent is busy, wait up to 30 minutes for it to become ready." }
        } else {
            "Send at the scheduled time, even while the Agent is busy."
        }))
        .size(layout.text_size_md())
        .color(if wait_for_ready {
            theme.text_muted.to_iced()
        } else {
            theme.warning.to_iced()
        }),
    ]
    .spacing(layout.padding_md());
    let mut form = column![]
        .spacing(layout.padding_xl())
        .padding(layout.padding_xl());
    if !existing.is_empty() {
        form = form.push(existing_tasks(existing, on_edit, on_stop, theme, layout));
    }
    let mut form = form.push(input).push(when).push(behavior);
    if let Some(message) = error {
        form = form.push(
            text(tr_owned(message.to_owned()))
                .size(layout.scale(12.0))
                .color(theme.error.to_iced()),
        );
    }

    let mut target = column![
        text(project.map_or_else(|| target_label.to_owned(), |project| project.name.clone()))
            .size(layout.scale(13.0))
            .color(theme.text_primary.to_iced()),
        text(format!("{tool_label} · {target_label}"))
            .size(layout.text_size_md())
            .color(theme.text_secondary.to_iced()),
    ]
    .spacing(layout.padding_sm());
    if let Some(project) = project {
        target = target.push(
            text(format!(
                "{} · {}",
                tr_owned(project.location_label()),
                project.path
            ))
            .size(layout.text_size_md())
            .color(theme.text_muted.to_iced())
            .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
        );
    }
    let header = column![
        row![
            column![
                text(tr(if editing {
                    "Edit scheduled input"
                } else {
                    "Schedule input"
                }))
                .size(layout.scale(20.0))
                .color(theme.text_primary.to_iced()),
                text(tr(if editing {
                    "Change this task; saving replaces its settings."
                } else {
                    "Send a message later to this session."
                }))
                .size(layout.scale(12.0))
                .color(theme.text_secondary.to_iced()),
            ]
            .spacing(layout.padding_sm()),
            container(text("")).width(Length::Fill),
            dismiss_button(on_cancel.clone(), theme, layout),
        ]
        .align_y(iced::Alignment::Start)
        .spacing(layout.padding_md()),
        container(target)
            .padding(layout.padding_lg())
            .width(Length::Fill)
            .style(inset_style(theme, layout)),
    ]
    .spacing(layout.padding_lg())
    .padding(layout.padding_xl());

    let summary = column![
        text(tr(if time.frequency == ScheduleFrequency::Repeat {
            "Next send:"
        } else {
            "Scheduled for:"
        }))
        .size(layout.text_size_md())
        .color(theme.text_secondary.to_iced()),
        text(
            time.resolved_label
                .clone()
                .unwrap_or_else(|| tr("Choose a valid date and time").to_owned())
        )
        .size(layout.scale(13.0))
        .color(if time.error.is_none() {
            theme.accent.to_iced()
        } else {
            theme.text_muted.to_iced()
        }),
    ]
    .spacing(layout.padding_sm())
    .width(Length::Fill);
    let summary = match (&time.repeat_end_summary, time.frequency) {
        (Some(line), ScheduleFrequency::Repeat) if time.error.is_none() => summary.push(
            text(line.clone())
                .size(layout.text_size_md())
                .color(theme.text_secondary.to_iced()),
        ),
        _ => summary,
    };
    let create = button(
        text(tr(if editing {
            "Save changes"
        } else {
            "Create schedule"
        }))
        .size(layout.scale(12.0)),
    )
    .padding([layout.padding_lg(), layout.padding_xl()])
    .style(primary_style(theme, layout))
    .on_press_maybe(can_schedule.then_some(on_create));
    let cancel = button(text(tr("Cancel")).size(layout.scale(12.0)))
        .padding([layout.padding_lg(), layout.padding_md()])
        .style(icon_button_style(theme, false, layout))
        .on_press(on_cancel.clone());
    let footer = column![
        summary,
        text(tr(
            "Keep MuxDock running and this session open until delivery."
        ))
        .size(layout.text_size_md())
        .color(theme.text_muted.to_iced()),
        row![
            text(tr("Ctrl/Cmd+Enter to schedule"))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
            container(text("")).width(Length::Fill),
            cancel,
            create,
        ]
        .spacing(layout.padding_md())
        .align_y(iced::Alignment::Center),
    ]
    .spacing(layout.padding_md())
    .padding(layout.padding_xl());
    let card = container(column![
        header,
        divider(theme),
        scrollable(form)
            .height(Length::Fill)
            .style(crate::style::auto_hide_scrollable_style(theme)),
        divider(theme),
        footer,
    ])
    .width(Length::Fill)
    .max_width(layout.scale(600.0))
    .height(Length::Fill)
    .max_height(layout.scale(780.0))
    .style(modal_card_style(theme, layout));
    schedule_shell(card.into(), on_cancel, theme, layout)
}

/// The tasks this session already has, each with Edit and Stop.
fn existing_tasks<'a, Message: Clone + 'a>(
    existing: &[ExistingScheduleRow],
    on_edit: impl Fn(String) -> Message + 'a,
    on_stop: impl Fn(String) -> Message + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut list = column![
        text(format!(
            "{} · {}",
            tr("Tasks already set for this session"),
            existing.len()
        ))
        .size(layout.scale(13.0))
        .color(theme.text_secondary.to_iced()),
    ]
    .spacing(layout.padding_md());
    for row in existing {
        let edit = button(
            text(tr(if row.editing { "Editing" } else { "Edit" })).size(layout.text_size_md()),
        )
        .padding(layout.padding_md())
        .style(choice_style(theme, row.editing, layout))
        .on_press_maybe((!row.editing).then(|| on_edit(row.id.clone())));
        let stop = button(text(tr("Stop")).size(layout.text_size_md()))
            .padding(layout.padding_md())
            .style(icon_button_style(theme, false, layout))
            .on_press(on_stop(row.id.clone()));
        list = list.push(
            container(
                row![
                    column![
                        text(row.preview.clone())
                            .size(layout.scale(13.0))
                            .color(theme.text_primary.to_iced())
                            .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
                        text(row.detail.clone())
                            .size(layout.text_size_md())
                            .color(theme.text_secondary.to_iced()),
                    ]
                    .spacing(layout.padding_sm())
                    .width(Length::Fill),
                    edit,
                    stop,
                ]
                .spacing(layout.padding_md())
                .align_y(iced::Alignment::Center),
            )
            .padding(layout.padding_lg())
            .width(Length::Fill)
            .style(inset_style(theme, layout)),
        );
    }
    list.into()
}

fn section_heading<'a, Message: 'a>(
    number: &'static str,
    label: &'static str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    row![
        container(
            text(number)
                .size(layout.text_size_md())
                .color(theme.accent.to_iced())
        )
        .center_x(layout.scale(22.0))
        .center_y(layout.scale(22.0))
        .style(inset_style(theme, layout)),
        text(tr(label))
            .size(layout.scale(13.0))
            .color(theme.text_primary.to_iced()),
    ]
    .spacing(layout.padding_md())
    .align_y(iced::Alignment::Center)
    .into()
}

fn divider<'a, Message: 'a>(theme: &'a ThemeTokens) -> Element<'a, Message> {
    rule::horizontal(1)
        .style(move |_t| rule::Style {
            color: theme.border_subtle.to_iced(),
            radius: 0.0.into(),
            fill_mode: rule::FillMode::Full,
            snap: true,
        })
        .into()
}

fn inset_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let background = theme.bg_elevated.to_iced();
    let border = theme.border_subtle.to_iced();
    move |_t| container::Style {
        background: Some(background.into()),
        border: iced::Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.scale(6.0).into(),
        },
        ..Default::default()
    }
}

fn choice_style(
    theme: &ThemeTokens,
    selected: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let theme = theme.clone();
    move |_t, status| {
        if status == button::Status::Disabled {
            return button::Style {
                background: Some(theme.bg_elevated.to_iced().into()),
                text_color: theme.text_disabled.to_iced(),
                border: iced::Border {
                    color: theme.border_subtle.to_iced(),
                    width: layout.border_thin(),
                    radius: layout.scale(6.0).into(),
                },
                ..Default::default()
            };
        }
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if selected {
                    with_alpha(theme.accent, 0.12)
                } else if hovered {
                    theme.hover
                } else {
                    theme.bg_input
                }
                .to_iced()
                .into(),
            ),
            text_color: if selected {
                theme.accent
            } else {
                theme.text_primary
            }
            .to_iced(),
            border: iced::Border {
                color: if selected { theme.accent } else { theme.border }.to_iced(),
                width: layout.border_thin(),
                radius: layout.scale(6.0).into(),
            },
            ..Default::default()
        }
    }
}

fn primary_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let theme = theme.clone();
    move |_t, status| {
        let background = match status {
            button::Status::Disabled => theme.bg_elevated,
            button::Status::Hovered | button::Status::Pressed => theme.accent_hover,
            button::Status::Active => theme.accent,
        };
        let color = if status == button::Status::Disabled {
            theme.text_disabled.to_iced()
        } else if 0.2126 * background.r + 0.7152 * background.g + 0.0722 * background.b > 0.6 {
            iced::Color::BLACK
        } else {
            iced::Color::WHITE
        };
        button::Style {
            background: Some(background.to_iced().into()),
            text_color: color,
            border: iced::Border {
                radius: layout.scale(6.0).into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

fn dismiss_button<'a, Message: Clone + 'a>(
    on_dismiss: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    tooltip(
        button(text("×").size(layout.scale(20.0)))
            .padding([layout.padding_sm(), layout.padding_md()])
            .style(icon_button_style(theme, false, layout))
            .on_press(on_dismiss),
        text(tr("Close · Esc")).size(layout.text_size_md()),
        tooltip::Position::Bottom,
    )
    .into()
}

fn schedule_shell<'a, Message: Clone + 'a>(
    card: Element<'a, Message>,
    on_dismiss: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    // Insets belong inside the scrim so its outside-click target fills the window.
    modal_shell_with_padding(card, on_dismiss, theme, layout.padding_xl().into())
}

fn time_stepper<'a, Message: Clone + 'a>(
    value: &str,
    field: TimeField,
    on_action: impl Fn(TimeAction) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let input_action = on_action.clone();
    let input = text_input("", value)
        .on_input(move |value| input_action(TimeAction::Draft(field, value)))
        .width(Length::Fixed(layout.scale(64.0)))
        .align_x(iced::alignment::Horizontal::Center)
        .size(layout.scale(13.0))
        .padding(layout.padding_md())
        .style(crate::settings_controls::input_style_fn(
            theme, layout, false,
        ));
    let step = |glyph, delta| {
        button(text(glyph).size(layout.text_size_md()))
            .padding([layout.padding_md(), layout.padding_md()])
            .style(icon_button_style(theme, false, layout))
            .on_press(on_action.clone()(TimeAction::Step(field, delta)))
    };
    row![step("−", -1), input, step("+", 1)]
        .spacing(layout.padding_sm())
        .align_y(iced::Alignment::Center)
        .into()
}

/// Date button, Today/Tomorrow, hour:minute and the optional calendar of the
/// active date draft (one-shot time or repeat end time).
fn date_time_fields<'a, Message: Clone + 'a>(
    time: &ScheduleTimeView,
    on_time_action: impl Fn(TimeAction) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let date = button(text(format!("{} ▾", time.date_label)).size(layout.scale(12.0)))
        .padding(layout.padding_md())
        .style(choice_style(theme, time.calendar.is_some(), layout))
        .on_press(on_time_action(TimeAction::ToggleCalendar));
    let quick_date = |label: &'static str, action: TimeAction| {
        button(text(tr(label)).size(layout.text_size_md()))
            .padding(layout.padding_md())
            .style(icon_button_style(theme, false, layout))
            .on_press(on_time_action.clone()(action))
    };
    let mut fields = column![
        row![
            date,
            quick_date("Today", TimeAction::Today),
            quick_date("Tomorrow", TimeAction::Tomorrow)
        ]
        .spacing(layout.padding_md())
        .align_y(iced::Alignment::Center),
        row![
            time_stepper(
                &time.hour,
                TimeField::Hour,
                on_time_action.clone(),
                theme,
                layout
            ),
            text(":").size(layout.scale(16.0)),
            time_stepper(
                &time.minute,
                TimeField::Minute,
                on_time_action.clone(),
                theme,
                layout
            ),
            text(tr("24-hour time"))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
        ]
        .spacing(layout.padding_md())
        .align_y(iced::Alignment::Center),
    ]
    .spacing(layout.padding_md());
    if let Some(calendar) = &time.calendar {
        fields = fields.push(
            container(calendar_picker(calendar, on_time_action, theme, layout))
                .max_width(layout.scale(320.0))
                .width(Length::Fill),
        );
    }
    fields.into()
}

fn calendar_picker<'a, Message: Clone + 'a>(
    calendar: &CalendarView,
    on_action: impl Fn(TimeAction) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let nav = |label_text, delta| {
        button(text(label_text).size(layout.text_size_md()))
            .padding(layout.padding_xs())
            .style(icon_button_style(theme, false, layout))
            .on_press(on_action.clone()(TimeAction::ShiftMonth(delta)))
    };
    let mut grid = column![
        row![
            nav("‹", -1),
            container(text(calendar.month_label.clone()).size(layout.text_size_sm()))
                .width(Length::Fill)
                .center_x(Length::Fill),
            nav("›", 1),
        ]
        .align_y(iced::Alignment::Center)
    ]
    .spacing(layout.padding_xs());
    let mut weekdays = row![].spacing(layout.padding_xs());
    for label in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] {
        weekdays = weekdays.push(
            container(
                text(tr(label))
                    .size(layout.text_size_xs())
                    .color(theme.text_muted.to_iced()),
            )
            .width(Length::FillPortion(1))
            .center_x(Length::Fill),
        );
    }
    grid = grid.push(weekdays);
    for week in calendar.days.chunks(7) {
        let mut cells = row![].spacing(layout.padding_xs());
        for column in 0..7 {
            let date = week.get(column).copied().flatten();
            let cell = button(
                text(date.map_or_else(String::new, |date| date.day.to_string()))
                    .size(layout.text_size_sm())
                    .color(if date.is_some_and(|date| date < calendar.today) {
                        theme.text_disabled.to_iced()
                    } else if date == Some(calendar.today) && date != Some(calendar.selected) {
                        theme.accent.to_iced()
                    } else {
                        theme.text_primary.to_iced()
                    }),
            )
            .width(Length::FillPortion(1))
            .padding(layout.padding_xs())
            .style(icon_button_style(
                theme,
                date == Some(calendar.selected),
                layout,
            ))
            .on_press_maybe(
                date.filter(|date| *date >= calendar.today)
                    .map(|date| on_action.clone()(TimeAction::SelectDate(date))),
            );
            cells = cells.push(cell);
        }
        grid = grid.push(cells);
    }
    container(grid)
        .padding(layout.padding_sm())
        .style(crate::style::surface_container_style(theme, layout))
        .into()
}

/// Attention is separate from history so failures remain visible above completed work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InventorySection {
    Attention,
    Paused,
    Pending,
    History,
}

fn inventory_section(state: ScheduledInputState) -> InventorySection {
    match state {
        ScheduledInputState::NeedsAttention => InventorySection::Attention,
        ScheduledInputState::Paused => InventorySection::Paused,
        ScheduledInputState::Scheduled
        | ScheduledInputState::WaitingForAgent
        | ScheduledInputState::Sending => InventorySection::Pending,
        ScheduledInputState::Sent
        | ScheduledInputState::Cancelled
        | ScheduledInputState::Skipped => InventorySection::History,
    }
}

fn section_rows(
    inventory: &ScheduledInventoryView,
    section: InventorySection,
) -> Vec<&ScheduledInventoryRow> {
    let mut rows: Vec<_> = inventory
        .rows
        .iter()
        .filter(|item| inventory_section(item.schedule.state) == section)
        .collect();
    rows.sort_by(|left, right| {
        let order = match section {
            InventorySection::Pending => left.schedule.due_at_ms.cmp(&right.schedule.due_at_ms),
            InventorySection::Attention | InventorySection::Paused | InventorySection::History => {
                right
                    .schedule
                    .sent_at_ms
                    .unwrap_or(right.schedule.due_at_ms)
                    .cmp(&left.schedule.sent_at_ms.unwrap_or(left.schedule.due_at_ms))
            }
        };
        order.then_with(|| left.schedule.id.cmp(&right.schedule.id))
    });
    rows
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn scheduled_input_list<'a, Message: Clone + 'a>(
    inventory: &ScheduledInventoryView,
    on_cancel: impl Fn(String) -> Message + Clone + 'a,
    on_retry: impl Fn(String) -> Message + Clone + 'a,
    on_pause: impl Fn(String) -> Message + Clone + 'a,
    on_resume: impl Fn(String, ScheduledResumeTarget) -> Message + Clone + 'a,
    on_remove: impl Fn(String) -> Message + Clone + 'a,
    on_open_session: impl Fn(String) -> Message + Clone + 'a,
    on_open_project: impl Fn(String, AgentTool) -> Message + Clone + 'a,
    on_edit: impl Fn(String) -> Message + Clone + 'a,
    on_clear_finished: Message,
    on_dismiss: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut body = column![].spacing(layout.padding_xl());
    for (section, label) in [
        (InventorySection::Attention, "Needs attention"),
        (InventorySection::Paused, "Paused plans"),
        (InventorySection::Pending, "Upcoming"),
        (InventorySection::History, "History"),
    ] {
        let rows = section_rows(inventory, section);
        if rows.is_empty() {
            continue;
        }
        let mut group = column![
            text(format!("{} · {}", tr(label), rows.len()))
                .size(layout.scale(12.0))
                .color(if section == InventorySection::Attention {
                    theme.warning.to_iced()
                } else {
                    theme.text_secondary.to_iced()
                }),
        ]
        .spacing(layout.padding_md());
        for item in rows {
            group = group.push(inventory_card(
                item,
                on_cancel.clone(),
                on_retry.clone(),
                on_pause.clone(),
                on_resume.clone(),
                &inventory.resume_targets,
                on_remove.clone(),
                on_open_session.clone(),
                on_open_project.clone(),
                on_edit.clone(),
                theme,
                layout,
            ));
        }
        body = body.push(group);
    }
    if inventory.rows.is_empty() {
        body = body.push(
            container(
                column![
                    text(tr("No scheduled input"))
                        .size(layout.scale(16.0))
                        .color(theme.text_primary.to_iced()),
                    text(tr(
                        "Open an Agent's session menu to schedule your first message."
                    ))
                    .size(layout.scale(12.0))
                    .color(theme.text_secondary.to_iced()),
                ]
                .spacing(layout.padding_md())
                .align_x(iced::Alignment::Center),
            )
            .width(Length::Fill)
            .padding([layout.scale(64.0), layout.padding_xl()]),
        );
    }
    let finished_count = inventory
        .rows
        .iter()
        .filter(|item| item.schedule.is_removable())
        .count();
    let clear = button(
        text(format!("{} ({finished_count})", tr("Clear finished"))).size(layout.scale(12.0)),
    )
    .padding([layout.padding_md(), layout.padding_lg()])
    .style(icon_button_style(theme, false, layout))
    .on_press_maybe((finished_count > 0).then_some(on_clear_finished));
    let clear = tooltip(
        clear,
        container(
            text(tr("Clear finished records. Active and paused plans stay."))
                .size(layout.text_size_md())
                .color(theme.text_primary.to_iced()),
        )
        .padding(layout.padding_md())
        .style(modal_card_style(theme, layout)),
        tooltip::Position::Top,
    );
    let mut footer = column![].spacing(layout.padding_md());
    if let Some(error) = &inventory.error {
        footer = footer.push(
            text(tr_owned(error.clone()))
                .size(layout.scale(12.0))
                .color(theme.warning.to_iced()),
        );
    }
    footer = footer.push(
        row![
            clear,
            container(text("")).width(Length::Fill),
            button(text(tr("Close")).size(layout.scale(12.0)))
                .padding([layout.padding_md(), layout.padding_xl()])
                .style(choice_style(theme, false, layout))
                .on_press(on_dismiss.clone()),
        ]
        .align_y(iced::Alignment::Center),
    );
    let pending = inventory
        .rows
        .iter()
        .filter(|item| item.schedule.state.is_active())
        .count();
    let header = row![
        column![
            text(tr("Scheduled input"))
                .size(layout.scale(20.0))
                .color(theme.text_primary.to_iced()),
            text(format!(
                "{} · {pending}    {} · {}",
                tr("Upcoming"),
                tr("Total"),
                inventory.rows.len()
            ))
            .size(layout.scale(12.0))
            .color(theme.text_secondary.to_iced()),
        ]
        .spacing(layout.padding_sm()),
        container(text("")).width(Length::Fill),
        dismiss_button(on_dismiss.clone(), theme, layout),
    ]
    .align_y(iced::Alignment::Start);
    let card = container(column![
        container(header).padding(layout.padding_xl()),
        divider(theme),
        scrollable(container(body).padding(layout.padding_xl()))
            .height(Length::Fill)
            .style(crate::style::auto_hide_scrollable_style(theme)),
        divider(theme),
        container(footer).padding(layout.padding_xl()),
    ])
    .width(Length::Fill)
    .max_width(layout.scale(660.0))
    .height(Length::Fill)
    .max_height(layout.scale(720.0))
    .style(modal_card_style(theme, layout));
    schedule_shell(card.into(), on_dismiss, theme, layout)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn inventory_card<'a, Message: Clone + 'a>(
    item: &ScheduledInventoryRow,
    on_cancel: impl Fn(String) -> Message,
    on_retry: impl Fn(String) -> Message,
    on_pause: impl Fn(String) -> Message,
    on_resume: impl Fn(String, ScheduledResumeTarget) -> Message + 'a,
    resume_targets: &[ScheduledResumeTarget],
    on_remove: impl Fn(String) -> Message,
    on_open_session: impl Fn(String) -> Message,
    on_open_project: impl Fn(String, AgentTool) -> Message + 'a,
    on_edit: impl Fn(String) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let schedule = &item.schedule;
    let state_color = match schedule.state {
        ScheduledInputState::Sent => theme.success,
        ScheduledInputState::Cancelled
        | ScheduledInputState::Paused
        | ScheduledInputState::Skipped => theme.text_muted,
        ScheduledInputState::NeedsAttention | ScheduledInputState::WaitingForAgent => theme.warning,
        ScheduledInputState::Scheduled | ScheduledInputState::Sending => theme.accent,
    };
    let name = item.project.as_ref().map_or_else(
        || schedule.target_label.clone(),
        |project| project.name.clone(),
    );
    let agent = muxdock_core::launch_preset::agent_from_wire(&schedule.tool).map_or_else(
        || schedule.tool.clone(),
        |agent| agent.display_name().to_owned(),
    );
    let location = item.project.as_ref().map_or_else(
        || schedule.target_label.clone(),
        |project| tr_owned(project.location_label()),
    );
    let state = container(
        text(tr(
            if schedule.repeat.is_some() && schedule.state == ScheduledInputState::Cancelled {
                "Stopped"
            } else if schedule.is_completed_plan() {
                "Completed"
            } else {
                state_label(schedule.state)
            },
        ))
        .size(layout.text_size_md())
        .color(state_color.to_iced()),
    )
    .padding([layout.padding_sm(), layout.padding_md()])
    .style(move |_t| container::Style {
        background: Some(with_alpha(state_color, 0.12).to_iced().into()),
        border: iced::Border {
            radius: layout.scale(4.0).into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut header = row![
        text(name)
            .size(layout.scale(14.0))
            .color(theme.text_primary.to_iced())
            .width(Length::Fill),
        state,
        session_open_action(
            if item.has_open_session {
                "Switch to session"
            } else {
                "Open task session"
            },
            item.can_open_session
                .then(|| on_open_session(schedule.id.clone())),
            theme,
            layout
        ),
    ]
    .spacing(layout.padding_md())
    .align_y(iced::Alignment::Center);
    if schedule.is_removable() {
        header = header.push(tooltip(
            button(text("×").size(layout.scale(18.0)))
                .width(layout.scale(28.0))
                .height(layout.scale(28.0))
                .padding(0)
                .style(danger_icon_button_style(theme, layout))
                .on_press(on_remove(schedule.id.clone())),
            text(tr("Remove task record")).size(layout.text_size_md()),
            tooltip::Position::Bottom,
        ));
    }
    let prompt = tooltip(
        container(
            text(schedule.preview(120))
                .size(layout.scale(13.0))
                .color(theme.text_primary.to_iced())
                .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
        )
        .width(Length::Fill)
        .padding(layout.padding_lg())
        .style(inset_style(theme, layout)),
        container(
            text(schedule.text.clone())
                .size(layout.scale(12.0))
                .color(theme.text_primary.to_iced())
                .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
        )
        .max_width(layout.scale(500.0))
        .padding(layout.padding_lg())
        .style(modal_card_style(theme, layout)),
        tooltip::Position::Top,
    );
    let mut body = column![
        header,
        text(format!(
            "{agent} · {location} · {}",
            tr(if schedule.submit {
                "Send and run"
            } else {
                "Insert only"
            })
        ))
        .size(layout.text_size_md())
        .color(theme.text_secondary.to_iced()),
        text(if schedule.state == ScheduledInputState::Paused {
            tr("The next send is set when you resume.").to_owned()
        } else {
            item.time_label.clone()
        })
        .size(layout.scale(12.0))
        .color(state_color.to_iced()),
        prompt,
    ]
    .spacing(layout.padding_md());
    if let Some(repeat) = &schedule.repeat {
        let until = item
            .repeat_until_label
            .as_ref()
            .map_or_else(String::new, |until| {
                format!(" · {} {until}", tr("Ends at:"))
            });
        let line = format!(
            "{} · {} {} · {} {}{until}",
            repeat_interval_label(repeat.interval_ms),
            tr("Sent rounds:"),
            repeat_sent_progress(repeat),
            tr("Skipped rounds:"),
            repeat.skipped_count
        );
        body = body.push(
            text(line)
                .size(layout.scale(12.0))
                .color(theme.text_secondary.to_iced()),
        );
        if let Some(last) = &item.last_sent_label {
            body = body.push(
                text(format!("{} {last}", tr("Last sent:")))
                    .size(layout.text_size_md())
                    .color(theme.text_muted.to_iced()),
            );
        }
    } else if schedule.repeat_origin.is_some() {
        body = body.push(
            text(tr("Repeat delivery record"))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
        );
    }
    if item.live_share {
        body = body.push(
            text(tr(
                "Live Share task: the project is on the sharing computer and cannot be opened here",
            ))
            .size(layout.text_size_md())
            .color(theme.text_muted.to_iced()),
        );
    } else if let Some(project) = &item.project {
        body = body.push(
            text(project.path.clone())
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced())
                .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
        );
    } else {
        body = body.push(
            text(tr("Project path was not recorded"))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
        );
    }
    if let Some(error) = &schedule.last_error {
        body = body.push(
            text(tr_owned(error.clone()))
                .size(layout.scale(12.0))
                .color(theme.warning.to_iced()),
        );
    }
    if schedule.state == ScheduledInputState::NeedsAttention
        && !item.can_retry_original
        && schedule.repeat_origin.is_none()
    {
        body = body.push(
            text(tr(
                "The original session is closed. Open the project to create a new schedule.",
            ))
            .size(layout.text_size_md())
            .color(theme.text_secondary.to_iced()),
        );
    }
    if schedule.state == ScheduledInputState::NeedsAttention && schedule.repeat_origin.is_some() {
        body = body.push(
            text(tr(
                "This round will not be replayed. Resume the plan for future rounds.",
            ))
            .size(layout.text_size_md())
            .color(theme.text_secondary.to_iced()),
        );
    }
    if !item.can_open_session {
        body = body.push(
            text(tr("Session ID was not recorded."))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
        );
    }
    // A compact tool menu preserves all three explicit project actions without
    // repeating a full row of provider buttons on every record.
    let tools: Vec<_> = if item
        .project
        .as_ref()
        .is_some_and(|project| !project.path.trim().is_empty())
    {
        muxdock_core::agent_dock::launcher::ALL_AGENTS
            .into_iter()
            .map(ProjectTool)
            .collect()
    } else {
        Vec::new()
    };
    let id = schedule.id.clone();
    let project_picker: Element<'a, Message> = if tools.is_empty() {
        button(text(tr("Open project with…")).size(layout.text_size_md()))
            .padding(layout.padding_md())
            .style(choice_style(theme, false, layout))
            .into()
    } else {
        pick_list(tools, None::<ProjectTool>, move |tool| {
            on_open_project(id.clone(), tool.0)
        })
        .placeholder(tr("Open project with…"))
        .text_size(layout.text_size_md())
        .padding(layout.padding_md())
        .into()
    };
    let mut actions = if item.live_share {
        row![container(text("")).width(Length::Fill)]
    } else {
        row![project_picker, container(text("")).width(Length::Fill)]
    }
    .spacing(layout.padding_md())
    .align_y(iced::Alignment::Center);
    if item.can_edit {
        actions = actions.push(
            button(text(tr("Edit")).size(layout.text_size_md()))
                .padding(layout.padding_md())
                .style(choice_style(theme, false, layout))
                .on_press(on_edit(schedule.id.clone())),
        );
    }
    match schedule.state {
        ScheduledInputState::Scheduled | ScheduledInputState::WaitingForAgent => {
            if schedule.repeat.is_some() {
                actions = actions.push(
                    button(text(tr("Pause")).size(layout.text_size_md()))
                        .padding(layout.padding_md())
                        .style(choice_style(theme, false, layout))
                        .on_press(on_pause(schedule.id.clone())),
                );
            }
            actions = actions.push(
                button(
                    text(tr(if schedule.repeat.is_some() {
                        "Stop"
                    } else {
                        "Cancel"
                    }))
                    .size(layout.text_size_md()),
                )
                .padding(layout.padding_md())
                .style(icon_button_style(theme, false, layout))
                .on_press(on_cancel(schedule.id.clone())),
            );
        }
        ScheduledInputState::Paused => {
            let id = schedule.id.clone();
            if resume_targets.is_empty() {
                body = body.push(
                    text(tr(
                        "Open an Agent session, then choose it to resume this plan.",
                    ))
                    .size(layout.text_size_md())
                    .color(theme.text_secondary.to_iced()),
                );
            } else {
                body = body.push(
                    pick_list(
                        resume_targets.to_vec(),
                        None::<ScheduledResumeTarget>,
                        move |target| on_resume(id.clone(), target),
                    )
                    .placeholder(tr("Choose a session to resume…"))
                    .width(Length::Fill)
                    .text_size(layout.scale(12.0))
                    .padding(layout.padding_md()),
                );
            }

            actions = actions.push(
                button(text(tr("Stop")).size(layout.text_size_md()))
                    .padding(layout.padding_md())
                    .style(icon_button_style(theme, false, layout))
                    .on_press(on_cancel(schedule.id.clone())),
            );
        }
        ScheduledInputState::NeedsAttention if schedule.repeat_origin.is_none() => {
            actions = actions.push(
                button(text(tr("Retry now")).size(layout.text_size_md()))
                    .padding(layout.padding_md())
                    .style(choice_style(theme, false, layout))
                    .on_press_maybe(
                        item.can_retry_original
                            .then(|| on_retry(schedule.id.clone())),
                    ),
            );
        }
        ScheduledInputState::Sending
        | ScheduledInputState::Sent
        | ScheduledInputState::Cancelled
        | ScheduledInputState::Skipped
        | ScheduledInputState::NeedsAttention => {}
    }
    body = body.push(actions);
    let attention = schedule.state == ScheduledInputState::NeedsAttention;
    container(body)
        .width(Length::Fill)
        .padding(layout.padding_lg())
        .style(move |_t| container::Style {
            background: Some(theme.bg_surface.to_iced().into()),
            border: iced::Border {
                color: if attention {
                    with_alpha(theme.warning, 0.5)
                } else {
                    theme.border_subtle
                }
                .to_iced(),
                width: layout.border_thin(),
                radius: layout.scale(8.0).into(),
            },
            ..Default::default()
        })
        .into()
}

fn session_open_action<'a, Message: Clone + 'a>(
    label: &'static str,
    action: Option<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let foreground = theme.text_secondary.to_iced();
    let disabled = theme.text_disabled.to_iced();
    let size = layout.scale(28.0);
    let icon = crate::tool_icon::open_session_icon(
        if action.is_some() {
            foreground
        } else {
            disabled
        },
        layout.scale(16.0),
    );
    let open = button(container(icon).center_x(size).center_y(size))
        .width(size)
        .height(size)
        .padding(0)
        .style(icon_button_style(theme, false, layout))
        .on_press_maybe(action);
    tooltip(
        open,
        container(
            text(tr(label))
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced()),
        )
        .padding([layout.padding_xs(), layout.padding_sm()])
        .style(modal_card_style(theme, layout)),
        tooltip::Position::Bottom,
    )
    .into()
}

fn state_label(state: ScheduledInputState) -> &'static str {
    match state {
        ScheduledInputState::Scheduled => "Scheduled",
        ScheduledInputState::WaitingForAgent => "Waiting for Agent",
        ScheduledInputState::Sending => "Sending",
        ScheduledInputState::Sent => "Sent",
        ScheduledInputState::Cancelled => "Cancelled",
        ScheduledInputState::NeedsAttention => "Needs attention",
        ScheduledInputState::Paused => "Paused",
        ScheduledInputState::Skipped => "Skipped",
    }
}

/// `3/5` for a plan bounded by sends, `3` otherwise.
#[must_use]
pub fn repeat_sent_progress(repeat: &muxdock_core::scheduled_input::RepeatSchedule) -> String {
    repeat.max_sends.map_or_else(
        || repeat.sent_count.to_string(),
        |max| format!("{}/{max}", repeat.sent_count),
    )
}

#[must_use]
pub fn repeat_interval_label(interval_ms: i64) -> String {
    let (quantity, unit) = if interval_ms % 3_600_000 == 0 {
        (interval_ms / 3_600_000, DelayUnit::Hours)
    } else {
        (interval_ms / 60_000, DelayUnit::Minutes)
    };
    format!("{} {quantity} {unit}", tr("Every"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, state: ScheduledInputState, due_at_ms: i64) -> ScheduledInventoryRow {
        let mut schedule = ScheduledInput::new(
            id.into(),
            0,
            "original".into(),
            "codex".into(),
            "muxdock".into(),
            "continue".into(),
            true,
            true,
            due_at_ms,
            0,
        );
        schedule.state = state;
        ScheduledInventoryRow {
            schedule,
            project: None,
            time_label: String::new(),
            has_open_session: false,
            can_open_session: false,
            can_retry_original: false,
            last_sent_label: None,
            repeat_until_label: None,
            can_edit: false,
            live_share: false,
        }
    }

    #[test]
    fn inventory_groups_all_states_and_keeps_failures_out_of_history() {
        let inventory = ScheduledInventoryView {
            rows: vec![
                item("scheduled", ScheduledInputState::Scheduled, 30),
                item("waiting", ScheduledInputState::WaitingForAgent, 20),
                item("sending", ScheduledInputState::Sending, 10),
                item("sent", ScheduledInputState::Sent, 40),
                item("cancelled", ScheduledInputState::Cancelled, 50),
                item("failed", ScheduledInputState::NeedsAttention, 60),
            ],
            error: None,
            resume_targets: Vec::new(),
        };
        let ids = |section| {
            section_rows(&inventory, section)
                .iter()
                .map(|row| row.schedule.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(InventorySection::Attention), ["failed"]);
        assert_eq!(
            ids(InventorySection::Pending),
            ["sending", "waiting", "scheduled"]
        );
        assert_eq!(ids(InventorySection::History), ["cancelled", "sent"]);
        // Projection changes neither persisted order nor delivery identity.
        assert_eq!(inventory.rows[0].schedule.id, "scheduled");
        assert!(
            inventory
                .rows
                .iter()
                .all(|item| item.schedule.session_token == "original")
        );
    }

    #[test]
    fn history_uses_actual_send_time_and_ties_have_stable_order() {
        let mut sent = item("sent-late", ScheduledInputState::Sent, 10);
        sent.schedule.sent_at_ms = Some(50);
        let inventory = ScheduledInventoryView {
            rows: vec![
                item("z", ScheduledInputState::Cancelled, 20),
                sent,
                item("a", ScheduledInputState::Cancelled, 20),
            ],
            error: None,
            resume_targets: Vec::new(),
        };
        let rows = section_rows(&inventory, InventorySection::History);
        assert_eq!(
            rows.iter()
                .map(|item| item.schedule.id.as_str())
                .collect::<Vec<_>>(),
            ["sent-late", "a", "z"]
        );
    }
}
