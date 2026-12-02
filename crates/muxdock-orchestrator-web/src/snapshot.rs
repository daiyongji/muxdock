//! Explicit, bounded export of selected saved fields. Excludes raw Run input,
//! session/location identities, messages, credentials and browser capabilities.
use muxdock_core::manager::TaskPhase;
use muxdock_core::manager_workspace::ManagerWorkspace;
use serde_json::{Value, json};

use crate::api::Error;

pub fn export(saved: &ManagerWorkspace) -> Result<Value, Error> {
    let ledger = saved.ledger();
    if ledger.goals().len() + ledger.tasks().len() + saved.projects().len() > 4096 {
        return Err(Error("too_large"));
    }
    let mut remaining: usize = 256 * 1024;
    let mut take_text = |text: &str| -> Result<String, Error> {
        remaining = remaining
            .checked_sub(text.len())
            .ok_or(Error("too_large"))?;
        Ok(text.to_owned())
    };
    let name = take_text(&saved.settings().name)?;
    let mut goals = Vec::new();
    for (id, goal) in ledger.goals() {
        goals.push(json!({"id": take_text(&id.0)?, "objective": take_text(&goal.objective)?, "acceptance": take_text(&goal.acceptance)?}));
    }
    let mut tasks = Vec::new();
    for (id, task) in ledger.tasks() {
        let spec = task.revisions.last().ok_or(Error("unavailable"))?;
        let phase = match task.phase {
            TaskPhase::Ready => "ready",
            TaskPhase::Dispatching => "dispatching",
            TaskPhase::Executing => "executing",
            TaskPhase::AwaitingAcceptance => "awaiting_acceptance",
            TaskPhase::Accepted => "accepted",
        };
        tasks.push(json!({"id": take_text(&id.0)?, "goal_id": task.goal_id.as_ref().map(|id| take_text(&id.0)).transpose()?,
            "project_id": take_text(&task.project_id)?, "objective": take_text(&spec.objective)?,
            "scope": take_text(&spec.scope)?, "acceptance": take_text(&spec.acceptance)?, "phase": phase}));
    }
    let projects = saved
        .projects()
        .keys()
        .map(|id| take_text(id))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(
        json!({"name": name, "configuration_revision": saved.revision(), "ledger_revision": ledger.revision(),
        "snapshot_only": true, "projects": projects, "goals": goals, "tasks": tasks}),
    )
}
