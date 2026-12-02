//! Versioned task prerequisites satisfied only by prior committed acceptance.
//!
//! This records dependency order, not current artifact accessibility or native
//! input permission. Task revision nodes and accepted Run anchors stay explicit.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::manager::{
    Change, DecisionRequest, EventId, LedgerError, Run, RunId, RunRef, Task, TaskId,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum TaskDependency {
    AcceptedTaskRevision { task_id: TaskId, task_revision: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedDependency {
    pub task_id: TaskId,
    pub task_revision: u64,
    pub accepted_run: RunRef,
    pub acceptance_source: EventId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DependencyBlockReason {
    PendingAcceptance,
    SupersededWithoutAcceptance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyBlock {
    pub dependency: TaskDependency,
    pub reason: DependencyBlockReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyStatus {
    pub resolved: Vec<ResolvedDependency>,
    pub blocked: Vec<DependencyBlock>,
}

pub(crate) fn status(
    tasks: &BTreeMap<TaskId, Task>,
    runs: &BTreeMap<RunId, Run>,
    journal: &[DecisionRequest],
    task_id: &TaskId,
    revision: u64,
) -> Result<DependencyStatus, LedgerError> {
    let task = tasks
        .get(task_id)
        .ok_or(LedgerError::Invalid("unknown dependency task"))?;
    let index = revision_index(task, revision)?;
    let dependencies = task
        .dependencies
        .get(index)
        .ok_or(LedgerError::Invalid("missing task dependency revision"))?;
    let mut status = DependencyStatus::default();
    for dependency in dependencies {
        let TaskDependency::AcceptedTaskRevision {
            task_id,
            task_revision,
        } = dependency;
        let producer = tasks
            .get(task_id)
            .ok_or(LedgerError::Invalid("unknown dependency producer"))?;
        revision_index(producer, *task_revision)?;
        if let Some(resolved) = accepted_anchor(runs, journal, task_id, *task_revision)? {
            status.resolved.push(resolved);
        } else {
            status.blocked.push(DependencyBlock {
                dependency: dependency.clone(),
                reason: if *task_revision < producer.revisions.len() as u64 {
                    DependencyBlockReason::SupersededWithoutAcceptance
                } else {
                    DependencyBlockReason::PendingAcceptance
                },
            });
        }
    }
    Ok(status)
}

fn accepted_anchor(
    runs: &BTreeMap<RunId, Run>,
    journal: &[DecisionRequest],
    task_id: &TaskId,
    revision: u64,
) -> Result<Option<ResolvedDependency>, LedgerError> {
    let mut accepted = None;
    for decision in journal {
        for change in &decision.changes {
            if let Change::AcceptTask {
                task_id: producer,
                run_id,
                task_revision,
                ..
            } = change
                && producer == task_id
                && *task_revision == revision
            {
                let run = runs
                    .get(run_id)
                    .ok_or(LedgerError::Invalid("accepted dependency Run missing"))?;
                require(
                    &run.task_id == task_id
                        && run.task_revision == revision
                        && run.report.is_some()
                        && run.stopped_evidence.is_some(),
                    "accepted dependency Run mismatch",
                )?;
                require(
                    accepted.is_none(),
                    "duplicate acceptance for one dependency revision",
                )?;
                accepted = Some(ResolvedDependency {
                    task_id: task_id.clone(),
                    task_revision: revision,
                    accepted_run: RunRef {
                        run_id: run_id.clone(),
                        task_revision: revision,
                        launch_id: run.session.launch_id.clone(),
                    },
                    acceptance_source: decision.source_event.clone(),
                });
            }
        }
    }
    Ok(accepted)
}

/// Validate the complete candidate, including forward references inside one
/// atomic decision. Kahn's algorithm avoids recursion on deep task histories.
pub(crate) fn validate_graph(tasks: &BTreeMap<TaskId, Task>) -> Result<(), LedgerError> {
    let mut indegree = BTreeMap::new();
    let mut edges: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (id, task) in tasks {
        require(
            task.revisions.len() == task.dependencies.len(),
            "task/dependency history length mismatch",
        )?;
        for (index, dependencies) in task.dependencies.iter().enumerate() {
            let node = (id, index as u64 + 1);
            indegree.entry(node).or_insert(0_usize);
            let mut unique = BTreeSet::new();
            for dependency in dependencies {
                require(unique.insert(dependency), "duplicate task dependency")?;
                let TaskDependency::AcceptedTaskRevision {
                    task_id,
                    task_revision,
                } = dependency;
                let producer = tasks
                    .get(task_id)
                    .ok_or(LedgerError::Invalid("unknown dependency producer"))?;
                revision_index(producer, *task_revision)?;
                let target = (task_id, *task_revision);
                require(node != target, "task revision depends on itself")?;
                *indegree.entry(target).or_insert(0) += 1;
                edges.entry(node).or_default().push(target);
            }
        }
    }
    let mut ready: Vec<_> = indegree
        .iter()
        .filter_map(|(node, count)| (*count == 0).then_some(*node))
        .collect();
    let mut visited = 0;
    while let Some(node) = ready.pop() {
        visited += 1;
        if let Some(targets) = edges.get(&node) {
            for target in targets {
                let count = indegree
                    .get_mut(target)
                    .ok_or(LedgerError::Invalid("dependency graph target missing"))?;
                *count -= 1;
                if *count == 0 {
                    ready.push(*target);
                }
            }
        }
    }
    require(
        visited == indegree.len(),
        "cyclic task revision dependencies",
    )
}

fn revision_index(task: &Task, revision: u64) -> Result<usize, LedgerError> {
    let index = revision
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .ok_or(LedgerError::Invalid("invalid dependency task revision"))?;
    require(
        index < task.revisions.len(),
        "unknown dependency task revision",
    )?;
    Ok(index)
}

fn require(condition: bool, reason: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(reason))
    }
}

#[cfg(test)]
#[path = "manager_dependencies_tests.rs"]
mod tests;
