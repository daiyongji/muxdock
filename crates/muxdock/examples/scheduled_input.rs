//! Interactive preview of the production scheduling UI; no PTYs or user stores.
//!
//! `cargo run -p muxdock --example scheduled_input -- --list --light --english`
//! Other flags: --at-time, --calendar, --repeat, --paused, --immediate,
//! --count, --until, --empty, --small, --zoom, --interactive.
//! `MUXDOCK_SCHEDULE_CAPTURE` saves a PNG of the actual renderer and exits.

// The app also edits existing tasks (ADR-0251); this preview only creates.
#[allow(dead_code)]
#[path = "../src/scheduled_input_form.rs"]
mod scheduled_input_form;

use chrono::Local;
use iced::widget::{button, column, container, row, text, text_editor};
use iced::{Element, Length, Task, window};
use muxdock_core::project_view::ProjectTarget;
use muxdock_core::scheduled_input::{ScheduledInput, ScheduledInputState, ScheduledProject};
use muxdock_core::settings::UiLanguage;
use muxdock_theme::{ThemeTokens, dark_plus, light_plus};
use muxdock_ui::layout::LayoutScale;
use muxdock_ui::scheduled_input::{
    RepeatEnd, ScheduleFrequency, ScheduledInventoryRow, ScheduledInventoryView,
    ScheduledResumeTarget, TimeAction,
};
use scheduled_input_form::ScheduleTimeForm;

#[derive(Debug, Clone)]
enum Message {
    Text(text_editor::Action),
    Time(TimeAction),
    Continue,
    Submit(bool),
    Wait(bool),
    Create,
    Close,
    List(bool),
    Theme,
    Language,
    Cancel(String),
    Retry(String),
    Pause(String),
    Resume(String, ScheduledResumeTarget),
    Remove(String),
    Clear,
    Open(String),
    Capture,
    Screenshot(window::Screenshot),
}

enum PreviewMode {
    Create,
    Inventory,
    Closed,
}

struct Preview {
    tokens: ThemeTokens,
    light: bool,
    mode: PreviewMode,
    editor: text_editor::Content,
    time: ScheduleTimeForm,
    submit: bool,
    wait: bool,
    project: ScheduledProject,
    inventory: ScheduledInventoryView,
    layout: LayoutScale,
}

fn boot() -> (Preview, Task<Message>) {
    let args: Vec<_> = std::env::args().collect();
    let flag = |name| args.iter().any(|arg| arg == name);
    muxdock_ui::i18n::set_language(if flag("--english") {
        UiLanguage::English
    } else {
        UiLanguage::SimplifiedChinese
    });
    let now = Local::now();
    let project = ScheduledProject {
        project_id: None,
        name: "muxdock".into(),
        path: "D:\\git\\muxdock".into(),
        target: ProjectTarget::Local,
    };
    let mut time = ScheduleTimeForm::new(now);
    if flag("--repeat") || flag("--paused") {
        time.apply(
            TimeAction::Frequency(ScheduleFrequency::Repeat),
            now.date_naive(),
        );
    }
    if flag("--immediate") {
        time.apply(TimeAction::RepeatImmediately(true), now.date_naive());
    }
    if flag("--count") {
        time.apply(
            TimeAction::RepeatEnd(RepeatEnd::AfterCount),
            now.date_naive(),
        );
    }
    if flag("--until") {
        time.apply(TimeAction::RepeatEnd(RepeatEnd::AtTime), now.date_naive());
    }
    if flag("--at-time") || flag("--calendar") {
        time.apply(TimeAction::TomorrowAtTwo, now.date_naive());
    }
    if flag("--calendar") {
        time.apply(TimeAction::ToggleCalendar, now.date_naive());
    }
    let rows = preview_rows(
        &project,
        now,
        flag("--empty"),
        flag("--repeat"),
        flag("--paused"),
    );
    let mut editor = text_editor::Content::with_text("continue");
    editor.perform(text_editor::Action::SelectAll);
    let capture =
        if std::env::var_os("MUXDOCK_SCHEDULE_CAPTURE").is_some() && !flag("--interactive") {
            Task::perform(
                async { tokio::time::sleep(std::time::Duration::from_secs(2)).await },
                |()| Message::Capture,
            )
        } else {
            Task::none()
        };
    (
        Preview {
            tokens: if flag("--light") {
                light_plus()
            } else {
                dark_plus()
            },
            light: flag("--light"),
            mode: if flag("--list") {
                PreviewMode::Inventory
            } else {
                PreviewMode::Create
            },
            editor,
            time,
            submit: true,
            wait: true,
            project,
            inventory: ScheduledInventoryView {
                rows,
                error: None,
                resume_targets: vec![ScheduledResumeTarget {
                    session_idx: 0,
                    session_token: "preview".into(),
                    label: "Codex · muxdock-a8 · Local".into(),
                }],
            },
            layout: LayoutScale::new(if flag("--zoom") { 1.25 } else { 1.0 }),
        },
        Task::batch([
            capture,
            iced::widget::operation::focus(muxdock_ui::scheduled_input::SCHEDULED_INPUT_EDITOR_ID),
        ]),
    )
}

fn preview_rows(
    project: &ScheduledProject,
    now: chrono::DateTime<Local>,
    empty: bool,
    repeat_plan: bool,
    paused: bool,
) -> Vec<ScheduledInventoryRow> {
    let mut rows = Vec::new();
    if !empty {
        for (index, state) in [
            ScheduledInputState::Scheduled,
            ScheduledInputState::WaitingForAgent,
            ScheduledInputState::NeedsAttention,
            ScheduledInputState::Sent,
            ScheduledInputState::Cancelled,
        ]
        .into_iter()
        .enumerate()
        {
            let mut schedule = ScheduledInput::new(format!("sample-{index}"), index, "preview".into(),
                "codex".into(), "muxdock · Local".into(),
                "检查项目的测试结果，修复失败项并汇报。\nReview the test results and report the outcome.".into(),
                true, true, now.timestamp_millis() + 30 * 60 * 1000, now.timestamp_millis());
            schedule.state = state;
            schedule.project = Some(project.clone());
            schedule.session_id = Some("sample-conversation".into());
            if index == 0 && (repeat_plan || paused) {
                schedule.due_at_ms = now.timestamp_millis() + 3 * 3_600_000;
                if let Err(error) = schedule.set_repeat(3 * 3_600_000) {
                    eprintln!("Invalid preview interval: {error}");
                }
                if let Err(error) = schedule.limit_repeat(Some(6), None) {
                    eprintln!("Invalid preview limit: {error}");
                }
                if let Some(repeat) = schedule.repeat.as_mut() {
                    repeat.sent_count = 4;
                    repeat.skipped_count = 1;
                }
                schedule.sent_at_ms = Some(now.timestamp_millis() - 3 * 3_600_000);
                if paused {
                    schedule.pause_repeat(None);
                }
            }
            if index == 3 && repeat_plan {
                // A plan that used up its sends.
                if schedule.set_repeat(3_600_000).is_ok()
                    && schedule.limit_repeat(Some(5), None).is_ok()
                    && let Some(repeat) = schedule.repeat.as_mut()
                {
                    repeat.sent_count = 5;
                }
            }
            if state == ScheduledInputState::NeedsAttention {
                schedule.last_error = Some("Session is no longer available".into());
            }
            let due_label = chrono::TimeZone::timestamp_millis_opt(&Local, schedule.due_at_ms)
                .single()
                .map_or_else(String::new, |due| due.format("%Y-%m-%d %H:%M").to_string());
            rows.push(ScheduledInventoryRow {
                schedule,
                project: Some(project.clone()),
                time_label: due_label,
                has_open_session: true,
                can_open_session: true,
                can_retry_original: state != ScheduledInputState::NeedsAttention,
                last_sent_label: Some(
                    (now - chrono::TimeDelta::hours(3))
                        .format("%Y-%m-%d %H:%M")
                        .to_string(),
                ),
                repeat_until_label: None,
                can_edit: false,
                live_share: false,
            });
        }
    }

    rows
}

fn create_preview_task(state: &mut Preview) {
    let now = Local::now();
    if let Ok(due) = state.time.resolve(&now)
        && !state.editor.text().trim().is_empty()
    {
        let mut schedule = ScheduledInput::new(
            format!("created-{}", now.timestamp_millis()),
            0,
            "preview".into(),
            "codex".into(),
            "muxdock · Local".into(),
            state.editor.text(),
            state.submit,
            state.wait,
            due.timestamp_millis(),
            now.timestamp_millis(),
        );
        schedule.project = Some(state.project.clone());
        let mut until_label = None;
        if let Ok(Some(interval)) = state.time.repeat_interval_ms() {
            let limited = schedule.set_repeat(interval).and_then(|()| {
                let limit = state.time.repeat_limit(&now)?;
                until_label = limit
                    .until_ms
                    .and_then(|ms| chrono::TimeZone::timestamp_millis_opt(&Local, ms).single())
                    .map(|time| time.format("%Y-%m-%d %H:%M").to_string());
                schedule.limit_repeat(limit.max_sends, limit.until_ms)
            });
            if let Err(error) = limited {
                state.inventory.error = Some(error.into());
                return;
            }
        }
        state.inventory.rows.push(ScheduledInventoryRow {
            schedule,
            project: Some(state.project.clone()),
            time_label: due.format("%Y-%m-%d %H:%M").to_string(),
            has_open_session: true,
            can_open_session: true,
            can_retry_original: true,
            last_sent_label: None,
            repeat_until_label: until_label,
            can_edit: true,
            live_share: false,
        });
        state.mode = PreviewMode::Inventory;
    }
}

fn update(state: &mut Preview, message: Message) -> Task<Message> {
    match message {
        Message::Text(action) => state.editor.perform(action),
        Message::Time(action) => state.time.apply(action, Local::now().date_naive()),
        Message::Continue => {
            state.editor = text_editor::Content::with_text("continue");
        }
        Message::Submit(value) => state.submit = value,
        Message::Wait(value) => state.wait = value,
        Message::Close => state.mode = PreviewMode::Closed,
        Message::Create => create_preview_task(state),
        Message::List(value) => {
            state.mode = if value {
                PreviewMode::Inventory
            } else {
                PreviewMode::Create
            };
        }
        Message::Theme => {
            state.light = !state.light;
            state.tokens = if state.light {
                light_plus()
            } else {
                dark_plus()
            };
        }
        Message::Language => {
            muxdock_ui::i18n::set_language(
                if muxdock_ui::i18n::language() == UiLanguage::English {
                    UiLanguage::SimplifiedChinese
                } else {
                    UiLanguage::English
                },
            );
        }
        Message::Cancel(id) | Message::Retry(id) => {
            if let Some(item) = state
                .inventory
                .rows
                .iter_mut()
                .find(|item| item.schedule.id == id)
            {
                item.schedule.state = if item.schedule.state == ScheduledInputState::NeedsAttention
                {
                    ScheduledInputState::Scheduled
                } else {
                    ScheduledInputState::Cancelled
                };
            }
        }
        Message::Remove(id) => state
            .inventory
            .rows
            .retain(|item| item.schedule.id != id || !item.schedule.is_removable()),
        Message::Clear => state
            .inventory
            .rows
            .retain(|item| !item.schedule.is_removable()),
        Message::Pause(id) => {
            if let Some(item) = state
                .inventory
                .rows
                .iter_mut()
                .find(|item| item.schedule.id == id)
            {
                item.schedule.pause_repeat(None);
            }
        }
        Message::Resume(id, target) => {
            if let Some(item) = state
                .inventory
                .rows
                .iter_mut()
                .find(|item| item.schedule.id == id)
            {
                if let Err(error) = item.schedule.resume_repeat(Local::now().timestamp_millis()) {
                    state.inventory.error = Some(error.into());
                } else {
                    item.schedule.session_idx = target.session_idx;
                    item.schedule.session_token = target.session_token;
                }
            }
        }
        Message::Open(id) => state.inventory.error = Some(format!("Preview action: {id}")),
        Message::Capture => {
            return window::latest().then(|id| {
                id.map_or_else(Task::none, |id| {
                    window::screenshot(id).map(Message::Screenshot)
                })
            });
        }
        Message::Screenshot(screenshot) => return save_capture(&screenshot),
    }
    Task::none()
}

fn save_capture(screenshot: &window::Screenshot) -> Task<Message> {
    if let Some(path) = std::env::var_os("MUXDOCK_SCHEDULE_CAPTURE") {
        if let Err(error) = image::save_buffer_with_format(
            path,
            &screenshot.rgba,
            screenshot.size.width,
            screenshot.size.height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        ) {
            eprintln!("Could not save scheduling preview: {error}");
        }
        return iced::exit();
    }
    Task::none()
}

fn view(state: &Preview) -> Element<'_, Message> {
    let controls = row![
        button("Create").on_press(Message::List(false)),
        button("Inventory").on_press(Message::List(true)),
        button("Light / Dark").on_press(Message::Theme),
        button("中文 / English").on_press(Message::Language),
        button("Capture").on_press(Message::Capture)
    ]
    .spacing(8)
    .padding(8);
    let modal = if matches!(state.mode, PreviewMode::Closed) {
        container(text("Closed. Choose Create or Inventory to reopen.")).into()
    } else if matches!(state.mode, PreviewMode::Inventory) {
        muxdock_ui::scheduled_input::scheduled_input_list(
            &state.inventory,
            Message::Cancel,
            Message::Retry,
            Message::Pause,
            Message::Resume,
            Message::Remove,
            Message::Open,
            |id, tool| Message::Open(format!("{id}: {}", tool.display_name())),
            |id| Message::Open(format!("edit {id}")),
            Message::Clear,
            Message::Close,
            &state.tokens,
            state.layout,
        )
    } else {
        let time = state.time.view(&Local::now());
        muxdock_ui::scheduled_input::scheduled_input_dialog(
            "muxdock-a8 · Local",
            "Codex",
            Some(&state.project),
            &state.editor,
            &time,
            time.error.is_none() && !state.editor.text().trim().is_empty(),
            state.submit,
            state.wait,
            None,
            Message::Text,
            Message::Time,
            Message::Continue,
            Message::Submit,
            Message::Wait,
            Message::Create,
            Message::Close,
            false,
            &[],
            |id| Message::Open(format!("edit {id}")),
            |id| Message::Open(format!("stop {id}")),
            &state.tokens,
            state.layout,
        )
    };
    column![
        controls,
        container(modal).width(Length::Fill).height(Length::Fill)
    ]
    .into()
}

fn theme(state: &Preview) -> iced::Theme {
    if state.light {
        iced::Theme::Light
    } else {
        iced::Theme::Dark
    }
}

fn main() -> iced::Result {
    let small = std::env::args().any(|arg| arg == "--small");
    iced::application(boot, update, view)
        .title("MuxDock scheduling preview")
        .theme(theme)
        .window_size(if small {
            (500.0, 560.0)
        } else {
            (880.0, 860.0)
        })
        .run()
}
