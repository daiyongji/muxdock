//! Pure display projection of the bounded, evidence-free ManagerReader view.
use std::fmt::Write;

use muxdock_core::manager::{GoalId, RunId, TaskId};
use muxdock_core::manager_messages::MessageId;
use muxdock_ui::i18n::tr;
use muxdock_ui::manager_panel::{
    Card, DetailSection, DetailTitle, MessageFilter, PanelError, Route,
};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Projection {
    pub cards: Vec<Card>,
    pub detail: Vec<DetailSection>,
    pub manager_name: Option<String>,
}

pub(super) fn route_label(route: &Route) -> String {
    match route {
        Route::Overview => tr("Overview").into(),
        Route::Goals | Route::Goal(_) => tr("Goals").into(),
        Route::Tasks { .. } | Route::Task { .. } => tr("Tasks").into(),
        Route::Runs(_) | Route::Run(_) => tr("Runs").into(),
        Route::Messages {
            filter: MessageFilter::PendingInbox,
            ..
        } => tr("Pending inbox").into(),
        Route::Messages { .. } | Route::Message(_) => tr("Messages").into(),
    }
}

pub(super) fn project(route: &Route, data: &Value) -> Result<Projection, PanelError> {
    let mut output = Projection::default();
    match route {
        Route::Overview => overview(data, &mut output)?,
        Route::Goals => list(data, &mut output, goal_card)?,
        Route::Tasks { .. } => list(data, &mut output, task_card)?,
        Route::Runs(_) => list(data, &mut output, run_card)?,
        Route::Messages { .. } => list(data, &mut output, message_card)?,
        Route::Goal(_) => goal_detail(data, &mut output)?,
        Route::Task { .. } => task_detail(data, &mut output)?,
        Route::Run(_) => run_detail(data, &mut output)?,
        Route::Message(_) => message_detail(data, &mut output)?,
    }
    Ok(output)
}

fn list(
    data: &Value,
    output: &mut Projection,
    card: fn(&Value) -> Result<Card, PanelError>,
) -> Result<(), PanelError> {
    let rows = data.as_array().ok_or(PanelError::InvalidData)?;
    if rows.len() > 32 {
        return Err(PanelError::TooLarge);
    }
    output.cards = rows.iter().map(card).collect::<Result<_, _>>()?;
    Ok(())
}
fn field<'a>(data: &'a Value, key: &str) -> Result<&'a str, PanelError> {
    data.get(key)
        .and_then(Value::as_str)
        .ok_or(PanelError::InvalidData)
}
fn number(data: &Value, key: &str) -> Result<u64, PanelError> {
    data.get(key)
        .and_then(Value::as_u64)
        .ok_or(PanelError::InvalidData)
}
fn preview(data: &Value, key: &str) -> Result<String, PanelError> {
    let value = data.get(key).ok_or(PanelError::InvalidData)?;
    if let Some(text) = value.as_str() {
        return Ok(text.into());
    }
    let text = field(value, "text")?;
    match value.get("truncated").and_then(Value::as_bool) {
        Some(true) => Ok(format!("{text}…")),
        Some(false) => Ok(text.into()),
        None => Err(PanelError::InvalidData),
    }
}
fn section(output: &mut Projection, title: DetailTitle, body: String) {
    output.detail.push(DetailSection { title, body });
}
fn link(output: &mut Projection, label: &'static str, subtitle: String, route: Route) {
    output.cards.push(Card {
        title: tr(label).into(),
        subtitle,
        route,
    });
}
fn messages(task_id: Option<TaskId>, run_id: Option<RunId>, filter: MessageFilter) -> Route {
    Route::Messages {
        task_id,
        run_id,
        filter,
    }
}
fn overview(data: &Value, output: &mut Projection) -> Result<(), PanelError> {
    let name = preview(data, "name")?;
    output.manager_name = Some(name.clone());
    section(
        output,
        DetailTitle::Summary,
        format!(
            "{name}\n{} · {}",
            field(data, "manager_id")?,
            field(data, "agent")?
        ),
    );
    let counts = [
        ("Goals", "goals", Route::Goals),
        ("Tasks", "tasks", Route::Tasks { goal_id: None }),
        (
            "Pending inbox",
            "pending_inbox",
            messages(None, None, MessageFilter::PendingInbox),
        ),
        (
            "Messages",
            "messages",
            messages(None, None, MessageFilter::All),
        ),
        (
            "Unreceived outbox",
            "unreceived_outbox",
            messages(None, None, MessageFilter::UnreceivedOutbox),
        ),
        (
            "Awaiting processing",
            "received_outbox_pending_processing",
            messages(None, None, MessageFilter::ReceivedOutboxPendingProcessing),
        ),
    ];
    for (label, key, route) in counts {
        link(output, label, number(data, key)?.to_string(), route);
    }
    section(
        output,
        DetailTitle::StoredState,
        display_fields(
            data,
            &[
                ("Linked projects", "linked_projects"),
                ("Stored Runs", "runs"),
                ("Launch budget", "native_launch_budget"),
                ("Recorded launch attempts", "local_native_launch_attempts"),
            ],
        )?,
    );
    if let Some(session) = data
        .get("native_manager_session")
        .filter(|value| !value.is_null())
    {
        section(
            output,
            DetailTitle::NativeManager,
            display_fields(
                session,
                &[
                    ("Agent", "agent"),
                    ("Native session ID", "native_session_id"),
                    ("Owned child PID", "child_pid"),
                    ("Binding observed", "binding_observed"),
                    ("Child exit observed", "child_exit_observed"),
                    ("Directory reserved", "directory_reserved"),
                ],
            )?,
        );
    }
    if let Some(memberships) = data.get("project_memberships") {
        let memberships = memberships.as_object().ok_or(PanelError::InvalidData)?;
        if !memberships.is_empty() {
            let mut body = String::new();
            for (id, membership) in memberships {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(id);
                match membership.get("agent") {
                    Some(Value::Null) => {}
                    Some(Value::String(agent)) => {
                        body.push_str(" · ");
                        body.push_str(agent);
                    }
                    _ => return Err(PanelError::InvalidData),
                }
            }
            section(output, DetailTitle::LinkedProjects, body);
        }
    }
    Ok(())
}
fn goal_card(data: &Value) -> Result<Card, PanelError> {
    let id = field(data, "id")?;
    Ok(Card {
        title: preview(data, "objective")?,
        subtitle: id.into(),
        route: Route::Goal(GoalId(id.into())),
    })
}
fn task_card(data: &Value) -> Result<Card, PanelError> {
    let id = field(data, "id")?;
    Ok(Card {
        title: preview(data, "objective")?,
        subtitle: format!(
            "{id} · r{} · {}",
            number(data, "selected_revision")?,
            field(data, "phase")?
        ),
        route: Route::Task {
            task_id: TaskId(id.into()),
            spec_revision: None,
        },
    })
}
fn run_card(data: &Value) -> Result<Card, PanelError> {
    let id = field(data, "id")?;
    Ok(Card {
        title: id.into(),
        subtitle: format!(
            "{} · r{}",
            field(data, "task_id")?,
            number(data, "task_revision")?
        ),
        route: Route::Run(RunId(id.into())),
    })
}
fn message_card(data: &Value) -> Result<Card, PanelError> {
    let id = field(data, "id")?;
    Ok(Card {
        title: preview(data, "body")?,
        subtitle: format!(
            "#{} · {} · {}",
            number(data, "sequence")?,
            field(data, "direction")?,
            field(&data["processing"], "state")?
        ),
        route: Route::Message(MessageId(id.into())),
    })
}
fn goal_detail(data: &Value, output: &mut Projection) -> Result<(), PanelError> {
    let id = GoalId(field(data, "id")?.into());
    section(output, DetailTitle::Summary, id.0.clone());
    section(
        output,
        DetailTitle::Objective,
        field(data, "objective")?.into(),
    );
    section(
        output,
        DetailTitle::Acceptance,
        field(data, "acceptance")?.into(),
    );
    link(
        output,
        "Tasks",
        String::new(),
        Route::Tasks { goal_id: Some(id) },
    );
    Ok(())
}
fn task_detail(data: &Value, output: &mut Projection) -> Result<(), PanelError> {
    let id = TaskId(field(data, "id")?.into());
    let selected = number(data, "selected_revision")?;
    let current = number(data, "current_revision")?;
    section(
        output,
        DetailTitle::Summary,
        format!(
            "{} · {}\n{}: {selected}\n{}: {current}",
            id.0,
            field(data, "project_id")?,
            tr("Selected revision"),
            tr("Current revision")
        ),
    );
    for (key, title) in [
        ("objective", DetailTitle::Objective),
        ("scope", DetailTitle::Scope),
        ("acceptance", DetailTitle::Acceptance),
    ] {
        section(output, title, field(data, key)?.into());
    }
    section(
        output,
        DetailTitle::StoredState,
        display_fields(
            data,
            &[
                ("Current task phase", "phase"),
                ("Current task acceptance", "acceptance_recorded"),
            ],
        )?,
    );
    section(
        output,
        DetailTitle::Dependencies,
        dependency_summary(&data["selected_dependencies"]["status_in_snapshot"])?,
    );
    link(output, "Runs", id.0.clone(), Route::Runs(id.clone()));
    link(
        output,
        "Messages",
        id.0.clone(),
        messages(Some(id.clone()), None, MessageFilter::All),
    );
    if let Some(goal) = data["goal_id"].as_str() {
        link(
            output,
            "Goals",
            goal.into(),
            Route::Goal(GoalId(goal.into())),
        );
    }
    if selected > 1 {
        link(
            output,
            "Previous revision",
            (selected - 1).to_string(),
            Route::Task {
                task_id: id.clone(),
                spec_revision: Some(selected - 1),
            },
        );
    }
    if selected != current {
        link(
            output,
            "Current revision",
            current.to_string(),
            Route::Task {
                task_id: id,
                spec_revision: None,
            },
        );
    }
    Ok(())
}
fn run_detail(data: &Value, output: &mut Projection) -> Result<(), PanelError> {
    let id = RunId(field(data, "id")?.into());
    let task = TaskId(field(data, "task_id")?.into());
    let revision = number(data, "task_revision")?;
    section(
        output,
        DetailTitle::Summary,
        format!(
            "{}\n{} · r{revision}\n{}: {}\n{}\n{} · {}",
            id.0,
            task.0,
            tr("Current revision"),
            number(data, "current_task_revision")?,
            field(&data["location"], "directory")?,
            field(&data["session"], "agent")?,
            field(&data["session"], "launch_id")?
        ),
    );
    section(output, DetailTitle::Input, field(data, "input")?.into());
    if let Some(report) = data["report"].as_str() {
        section(output, DetailTitle::Report, report.into());
    }
    let mut stored = display_fields(
        &data["stored"],
        &[
            ("Delivery recorded", "delivery"),
            ("Input phase recorded", "input_phase"),
            ("Launch attempted", "native_launch_attempted"),
            ("Directory reservation recorded", "local_directory_recorded"),
            ("Started receipt recorded", "started"),
            ("Report recorded", "report_recorded"),
            ("Stop evidence recorded", "stopped_evidence_recorded"),
            (
                "Prompt observation recorded",
                "claude_prompt_observation_recorded",
            ),
            (
                "Stop observation recorded",
                "claude_stop_observation_recorded",
            ),
            ("Cancellation requested", "cancellation_requested"),
        ],
    )?;
    write!(
        stored,
        "\n{}: {}\n{}: {}",
        tr("Origin"),
        field(data, "origin")?,
        tr("Intent retired"),
        data["retired_by"].is_string()
    )
    .map_err(|_| PanelError::InvalidData)?;
    section(output, DetailTitle::StoredState, stored);
    section(
        output,
        DetailTitle::Dependencies,
        dependency_summary(&data["dependency_status_in_snapshot"])?,
    );
    link(
        output,
        "Tasks",
        format!("{} · r{revision}", task.0),
        Route::Task {
            task_id: task.clone(),
            spec_revision: Some(revision),
        },
    );
    link(
        output,
        "Messages",
        id.0.clone(),
        messages(Some(task), Some(id), MessageFilter::All),
    );
    Ok(())
}
fn message_detail(data: &Value, output: &mut Projection) -> Result<(), PanelError> {
    let attribution = &data["attribution"];
    let task = TaskId(field(attribution, "task_id")?.into());
    let revision = number(attribution, "task_revision")?;
    section(
        output,
        DetailTitle::Summary,
        format!(
            "{} · #{}\n{} · r{revision}\n{}",
            field(data, "id")?,
            number(data, "sequence")?,
            task.0,
            field(data, "direction")?
        ),
    );
    section(output, DetailTitle::Message, field(data, "body")?.into());
    section(
        output,
        DetailTitle::StoredState,
        format!(
            "{}\n{}: {}",
            display_fields(
                data,
                &[
                    ("Message kind", "kind"),
                    ("Receipt acknowledged", "received")
                ]
            )?,
            tr("Processing recorded"),
            field(&data["processing"], "state")?
        ),
    );
    link(
        output,
        "Tasks",
        format!("{} · r{revision}", task.0),
        Route::Task {
            task_id: task,
            spec_revision: Some(revision),
        },
    );
    if let Some(run) = attribution["run"].as_object() {
        let id = run
            .get("run_id")
            .and_then(Value::as_str)
            .ok_or(PanelError::InvalidData)?;
        link(output, "Runs", id.into(), Route::Run(RunId(id.into())));
    }
    Ok(())
}
fn display_fields(data: &Value, fields: &[(&'static str, &str)]) -> Result<String, PanelError> {
    fields
        .iter()
        .map(|(label, key)| {
            let value = data.get(*key).ok_or(PanelError::InvalidData)?;
            Ok(format!("{}: {}", tr(label), display_value(value)))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|lines| lines.join("\n"))
}
fn display_value(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::String(value) => value.clone(),
        Value::Bool(value) => tr(if *value { "Yes" } else { "No" }).into(),
        Value::Number(value) => value.to_string(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| format!("{key} {}", display_value(value)))
            .collect::<Vec<_>>()
            .join(" · "),
        Value::Array(values) => values
            .iter()
            .map(display_value)
            .collect::<Vec<_>>()
            .join(" · "),
    }
}
fn dependency_summary(data: &Value) -> Result<String, PanelError> {
    let resolved = data["resolved"].as_array().ok_or(PanelError::InvalidData)?;
    let blocked = data["blocked"].as_array().ok_or(PanelError::InvalidData)?;
    let mut lines = Vec::new();
    for dependency in resolved {
        lines.push(format!(
            "{} · r{} · {}: {}",
            field(dependency, "task_id")?,
            number(dependency, "task_revision")?,
            tr("Acceptance recorded"),
            field(&dependency["accepted_run"], "run_id")?
        ));
    }
    for dependency in blocked {
        let target = &dependency["dependency"]["AcceptedTaskRevision"];
        lines.push(format!(
            "{} · r{} · {}",
            field(target, "task_id")?,
            number(target, "task_revision")?,
            field(dependency, "reason")?
        ));
    }
    if lines.is_empty() {
        lines.push("—".into());
    }
    Ok(lines.join("\n"))
}
