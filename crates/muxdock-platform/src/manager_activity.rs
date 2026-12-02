//! Limited Stop-time activity snapshots (ADR-0124). These are callback claims,
//! never a complete activity inventory or authority to release Run occupancy.

use muxdock_core::manager::RunRef;
use muxdock_core::manager_dispatch::ControlStamp;
use serde::{Deserialize, Serialize};

const MAX_ENTRIES: usize = 64;
const MAX_FIELD_BYTES: usize = 256;

/// Missing registry data is different from an explicitly reported empty array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryObservation<T> {
    NotReported,
    Reported(Vec<T>),
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BackgroundTaskObservation {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScheduledWakeObservation {
    pub id: String,
    pub schedule: String,
    pub recurring: bool,
}

/// An identity match is not source authentication against same-user processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAttribution {
    NoCallback,
    NoSubmissionGeneration,
    IdentityMismatch,
    ControllerChanged,
    BindingUnavailable,
    MatchesLiveBinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllActivityState {
    Unverified,
}

/// Read-only, ephemeral diagnostics for the original Run. No ledger event or
/// input/stop permit can be obtained from this view. Reopen starts unobserved.
#[derive(Debug, Clone)]
pub struct ActivityStopView {
    pub manager_id: muxdock_core::manager_workspace::ManagerId,
    pub run: RunRef,
    pub native_session_id: Option<String>,
    pub direct_child_alive: bool,
    pub callback_sequence: Option<u64>,
    pub callback_control: Option<ControlStamp>,
    pub attribution: StopAttribution,
    pub background_tasks: RegistryObservation<BackgroundTaskObservation>,
    pub scheduled_wakes: RegistryObservation<ScheduledWakeObservation>,
    /// Retained after callback consumption; the snapshot is not a live count.
    pub stop_hook_active: Option<bool>,
    pub observer_error: Option<String>,
    pub all_activity: AllActivityState,
}

/// Preserve field absence and explicit null separately. Invalid supplemental
/// fields must not prevent collection of an independently valid Stop event.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct StopActivityPayload {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_json"
    )]
    background_tasks: Option<serde_json::Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_json"
    )]
    session_crons: Option<serde_json::Value>,
}

fn present_json<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

impl StopActivityPayload {
    pub(crate) fn tasks(&self) -> RegistryObservation<BackgroundTaskObservation> {
        registry(
            self.background_tasks.as_ref(),
            |task: &BackgroundTaskObservation| {
                [&task.id, &task.kind, &task.status]
                    .into_iter()
                    .all(|s| valid_field(s))
            },
        )
    }

    pub(crate) fn wakes(&self) -> RegistryObservation<ScheduledWakeObservation> {
        registry(
            self.session_crons.as_ref(),
            |wake: &ScheduledWakeObservation| valid_field(&wake.id) && valid_field(&wake.schedule),
        )
    }
}

fn valid_field(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_FIELD_BYTES && !value.chars().any(char::is_control)
}

fn registry<T: for<'de> Deserialize<'de>>(
    value: Option<&serde_json::Value>,
    valid: impl Fn(&T) -> bool,
) -> RegistryObservation<T> {
    let Some(value) = value else {
        return RegistryObservation::NotReported;
    };
    let Some(array) = value.as_array().filter(|array| array.len() <= MAX_ENTRIES) else {
        return RegistryObservation::Rejected;
    };
    let mut entries = Vec::with_capacity(array.len());
    let mut ids = std::collections::BTreeSet::new();
    for raw in array {
        let Some(id) = raw.get("id").and_then(serde_json::Value::as_str) else {
            return RegistryObservation::Rejected;
        };
        let Ok(entry) = serde_json::from_value::<T>(raw.clone()) else {
            return RegistryObservation::Rejected;
        };
        if !valid(&entry) || !ids.insert(id) {
            return RegistryObservation::Rejected;
        }
        entries.push(entry);
    }
    RegistryObservation::Reported(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manager_activity_absent_empty_and_invalid_registries_are_distinct()
    -> Result<(), serde_json::Error> {
        let missing: StopActivityPayload = serde_json::from_value(json!({}))?;
        assert_eq!(missing.tasks(), RegistryObservation::NotReported);
        assert_eq!(missing.wakes(), RegistryObservation::NotReported);
        let empty: StopActivityPayload = serde_json::from_value(json!({
            "background_tasks": [], "session_crons": []
        }))?;
        assert_eq!(empty.tasks(), RegistryObservation::Reported(vec![]));
        assert_eq!(empty.wakes(), RegistryObservation::Reported(vec![]));
        for invalid in [json!(null), json!({}), json!([{}])] {
            let value: StopActivityPayload = serde_json::from_value(json!({
                "background_tasks": invalid, "session_crons": invalid
            }))?;
            assert_eq!(value.tasks(), RegistryObservation::Rejected);
            assert_eq!(value.wakes(), RegistryObservation::Rejected);
        }
        Ok(())
    }

    #[test]
    fn manager_activity_retains_identities_without_commands_prompts_or_invented_states()
    -> Result<(), serde_json::Error> {
        let value: StopActivityPayload = serde_json::from_value(json!({
            "background_tasks": [{"id":"task-1", "type":"future-kind", "status":"future-state",
                "command":"private command", "description":"private text"}],
            "session_crons": [{"id":"cron-1", "schedule":"* * * * *", "recurring":true,
                "prompt":"private prompt"}]
        }))?;
        assert_eq!(
            value.tasks(),
            RegistryObservation::Reported(vec![BackgroundTaskObservation {
                id: "task-1".into(),
                kind: "future-kind".into(),
                status: "future-state".into()
            }])
        );
        assert_eq!(
            value.wakes(),
            RegistryObservation::Reported(vec![ScheduledWakeObservation {
                id: "cron-1".into(),
                schedule: "* * * * *".into(),
                recurring: true
            }])
        );
        Ok(())
    }

    #[test]
    fn manager_activity_rejects_ambiguous_or_unbounded_registry_without_truncating()
    -> Result<(), serde_json::Error> {
        let entry = json!({"id":"task-1", "type":"shell", "status":"running"});
        for entries in [
            json!([entry, entry]),
            serde_json::Value::Array(vec![entry; MAX_ENTRIES + 1]),
            json!([{"id":"", "type":"shell", "status":"running"}]),
            json!([{"id":"task\n1", "type":"shell", "status":"running"}]),
            json!([{"id":"x".repeat(MAX_FIELD_BYTES + 1), "type":"shell", "status":"running"}]),
        ] {
            let value: StopActivityPayload =
                serde_json::from_value(json!({"background_tasks": entries}))?;
            assert_eq!(value.tasks(), RegistryObservation::Rejected);
        }
        Ok(())
    }
}
