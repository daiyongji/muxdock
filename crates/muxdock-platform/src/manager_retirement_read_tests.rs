//! Persisted provenance/retirement views; reading never advances input or messages.
use super::*;
use crate::manager_owned_test_fixture::Fixture;
use muxdock_core::manager::Change;
use muxdock_core::manager_messages::{MessageAttribution, MessageDraft, MessageEvent};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn read(f: &Fixture, query: Value) -> Result<ReadView, ReadError> {
    ManagerReader::new(
        FileManagerWorkspaces::at(f.store.root()),
        f.target.manager_id.clone(),
    )
    .read(serde_json::from_value(query).map_err(|_| ReadError::InvalidQuery)?)
}
fn discussion(f: &Fixture, id: &str, direction: MessageDirection, body: &str) -> Change {
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(f.target.run.clone()),
        },
        direction,
        kind: MessageKind::Question,
        body: body.into(),
    }))
}

#[test]
fn manager_retirement_reader_fresh_origin_is_not_a_launch_or_input_permit() -> TestResult {
    let f = Fixture::fresh("  untouched input\r\n\t中文")?;
    let before = f.fingerprint()?;
    let view = read(&f, json!({"view":"run","run_id":f.target.run.run_id}))?;
    assert!(view.snapshot_only);
    assert_eq!(
        view.data["origin"],
        serde_json::to_value(RunOrigin::OwnedFreshLocalClaude)?
    );
    assert!(view.data["retired_by"].is_null());
    for field in [
        "native_launch_attempted",
        "local_directory_recorded",
        "started",
        "stopped_evidence_recorded",
    ] {
        assert_eq!(view.data["stored"][field], false);
    }
    assert!(view.data["stored"]["input_phase"].is_null());
    assert_eq!(view.data["input"], "  untouched input\r\n\t中文");
    let list = read(&f, json!({"view":"runs","task_id":"task"}))?;
    assert_eq!(list.data[0]["origin"], view.data["origin"]);
    assert!(list.data[0]["retired_by"].is_null());
    assert_eq!(f.fingerprint()?, before);
    assert!(!f.directory.path().join("receipts").exists());
    Ok(())
}

#[test]
fn manager_retirement_reader_keeps_old_input_pending_messages_and_late_discussion_without_stop()
-> TestResult {
    let original = "  retired input\r\n\t中文\n";
    let f = Fixture::fresh(original)?;
    f.record(
        "pending-outbox",
        vec![discussion(
            &f,
            "pending-outbox",
            MessageDirection::Outbox,
            "  retain pending outbox\n",
        )],
    )?;
    f.retire()?;
    f.record(
        "late-inbox",
        vec![discussion(
            &f,
            "late-inbox",
            MessageDirection::Inbox,
            "late historical question",
        )],
    )?;
    let saved = f.snapshot()?;
    let before = f.fingerprint()?;
    let view = read(&f, json!({"view":"run","run_id":f.target.run.run_id}))?;
    assert!(view.snapshot_only);
    assert_eq!(
        view.data["origin"],
        serde_json::to_value(RunOrigin::OwnedFreshLocalClaude)?
    );
    assert_eq!(view.data["retired_by"], "fixture-retired");
    assert_eq!(view.data["input"], original);
    assert_eq!(view.data["stored"]["stopped_evidence_recorded"], false);
    assert_eq!(view.data["stored"]["native_launch_attempted"], false);
    assert!(view.data["stored"]["input_phase"].is_null());
    let outbox = read(
        &f,
        json!({"view":"messages","run_id":f.target.run.run_id,"filter":"unreceived_outbox"}),
    )?;
    let inbox = read(
        &f,
        json!({"view":"messages","run_id":f.target.run.run_id,"filter":"pending_inbox"}),
    )?;
    assert_eq!(outbox.data.as_array().ok_or("outbox missing")?.len(), 1);
    assert_eq!(inbox.data.as_array().ok_or("inbox missing")?.len(), 1);
    assert_eq!(outbox.data[0]["id"], "pending-outbox");
    assert_eq!(inbox.data[0]["id"], "late-inbox");
    let list = read(&f, json!({"view":"runs","task_id":"task"}))?;
    assert_eq!(list.data[0]["retired_by"], "fixture-retired");
    assert!(
        !serde_json::to_string(&(view, list, inbox, outbox))?
            .contains("PROVENANCE_FIXTURE_JOURNAL_ONLY")
    );
    assert_eq!(f.fingerprint()?, before);
    assert_eq!(f.snapshot()?, saved);
    Ok(())
}

#[test]
fn manager_retirement_reader_does_not_reclassify_or_retire_legacy_looking_fresh_ids() -> TestResult
{
    let f = Fixture::legacy("legacy preserved input")?;
    let before = f.fingerprint()?;
    assert!(f.retire().is_err());
    let view = read(&f, json!({"view":"run","run_id":f.target.run.run_id}))?;
    assert!(view.snapshot_only);
    assert_eq!(
        view.data["origin"],
        serde_json::to_value(RunOrigin::LegacyUnknown)?
    );
    assert!(view.data["retired_by"].is_null());
    assert_eq!(view.data["stored"]["stopped_evidence_recorded"], false);
    assert_eq!(view.data["input"], "legacy preserved input");
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}
