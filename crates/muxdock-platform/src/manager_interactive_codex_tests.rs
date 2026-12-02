use super::*;
use serde_json::json;
use std::io::Write;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn meta(id: &str, cwd: &std::path::Path, source: Value) -> Value {
    let mut record = json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":"2099-09-16T00:00:00Z"}});
    record["payload"]["source"] = source;
    record
}
fn event(payload: Value) -> Value {
    let mut record = json!({"type":"event_msg"});
    record["payload"] = payload;
    record
}
fn started() -> Value {
    event(json!({"type":"task_started","turn_id":"first"}))
}
fn prompt(text: &str) -> Value {
    event(json!({"type":"user_message","message":text}))
}
fn complete(turn: &str, text: &str) -> Value {
    event(json!({"type":"task_complete","turn_id":turn,"last_agent_message":text}))
}
fn bound(cwd: &std::path::Path) -> TurnTracker {
    let mut tracker = TurnTracker::new("session".into(), cwd.into(), "task".into());
    assert!(
        tracker
            .event(&meta("session", cwd, json!("cli")))
            .is_empty()
    );
    assert!(tracker.event(&started()).is_empty());
    assert!(matches!(
        tracker.event(&prompt("task")).as_slice(),
        [
            output::Observation::Session(_),
            output::Observation::Started
        ]
    ));
    tracker
}

#[test]
fn interactive_codex_requires_exact_identity_prompt_and_turn() -> TestResult {
    let root = tempfile::tempdir()?;
    let cwd = std::fs::canonicalize(root.path())?;
    for record in [
        meta("other", &cwd, json!("cli")),
        meta("session", &cwd.join("missing"), json!("cli")),
        meta("session", &cwd, json!({"subagent":{"thread_spawn":{}}})),
    ] {
        let mut tracker = TurnTracker::new("session".into(), cwd.clone(), "task".into());
        assert!(tracker.event(&record).is_empty());
        assert!(tracker.event(&started()).is_empty());
        assert!(tracker.event(&prompt("task")).is_empty());
        assert!(tracker.event(&complete("first", "unrelated")).is_empty());
        assert!(!tracker.bound);
    }
    let mut tracker = bound(&cwd);
    assert!(tracker.event(&complete("wrong", "unrelated")).is_empty());
    assert!(
        matches!(tracker.event(&complete("first", "correct")).as_slice(), [output::Observation::Result { report, .. }] if report == "correct")
    );
    assert!(tracker.event(&complete("first", "duplicate")).is_empty());
    assert!(tracker.event(&prompt("follow-up")).is_empty());
    Ok(())
}

#[test]
fn interactive_codex_interrupt_steering_and_empty_results_require_manual_review() -> TestResult {
    let root = tempfile::tempdir()?;
    let cwd = std::fs::canonicalize(root.path())?;
    for record in [
        prompt("follow-up"),
        event(json!({"type":"turn_aborted","turn_id":"first"})),
        event(json!({"type":"task_started","turn_id":"other"})),
        event(json!({"type":"error","message":"failed"})),
        complete("first", ""),
    ] {
        let mut tracker = bound(&cwd);
        assert!(matches!(
            tracker.event(&record).as_slice(),
            [output::Observation::Error(_)]
        ));
        assert!(tracker.event(&complete("first", "later answer")).is_empty());
    }
    Ok(())
}

#[test]
fn interactive_codex_discovery_ignores_old_and_sibling_sessions_and_tails_partial_utf8()
-> TestResult {
    let root = tempfile::tempdir()?;
    let cwd = std::fs::canonicalize(root.path())?;
    let home = root.path().join("codex");
    let directory = home.join("sessions/2099/09/16");
    std::fs::create_dir_all(&directory)?;
    let old = "00000000-0000-4000-8000-000000000001";
    let sibling = "00000000-0000-4000-8000-000000000002";
    let real = "00000000-0000-4000-8000-000000000003";
    let file = |id| directory.join(format!("rollout-2099-09-16T00-00-00-{id}.jsonl"));
    std::fs::write(file(old), format!("{}\n", meta(old, &cwd, json!("cli"))))?;
    let command = SpawnConfig {
        cwd: Some(cwd.clone()),
        env: [("CODEX_HOME".into(), home.to_string_lossy().into_owned())].into(),
        ..SpawnConfig::default()
    };
    let mut observer = Observer::new(&command, "task")?;
    for (id, text) in [(old, "task"), (sibling, "other task"), (real, "task")] {
        let mut writer = File::create(file(id))?;
        for record in [meta(id, &cwd, json!("cli")), started(), prompt(text)] {
            writeln!(writer, "{record}")?;
        }
    }
    let observations = observer.poll()?;
    assert!(
        matches!(observations.as_slice(), [output::Observation::Session(id), output::Observation::Started] if id == real)
    );
    let mut writer = std::fs::OpenOptions::new().append(true).open(file(real))?;
    let record = format!("{}\n", complete("first", "结果🙂"));
    let split = record.find('🙂').ok_or("emoji")? + 2;
    writer.write_all(&record.as_bytes()[..split])?;
    assert!(observer.poll()?.is_empty());
    writer.write_all(&record.as_bytes()[split..])?;
    assert!(
        matches!(observer.poll()?.as_slice(), [output::Observation::Result { report, .. }] if report == "结果🙂")
    );
    assert!(observer.poll()?.is_empty());
    Ok(())
}

/// A current-Codex `session_meta`: the TUI records `source: "vscode"`.
fn tui_meta(id: &str, cwd: &std::path::Path, originator: &str) -> Value {
    let mut record = meta(id, cwd, json!("vscode"));
    record["payload"]["originator"] = json!(originator);
    record
}
/// A current-Codex prompt record: an `item_completed` `UserMessage`.
fn prompt_item(text: &str) -> Value {
    event(json!({"type":"item_completed","turn_id":"first","item":{
        "type":"UserMessage","id":"item",
        "content":[{"type":"text","text":text,"text_elements":[]}]
    }}))
}
fn item(kind: &str) -> Value {
    event(json!({"type":"item_completed","turn_id":"first","item":{"type":kind,"id":"item"}}))
}
fn current_tracker(cwd: &std::path::Path, originator: &str) -> TurnTracker {
    let mut tracker = TurnTracker::new("session".into(), cwd.into(), "task".into());
    assert!(
        tracker
            .event(&tui_meta("session", cwd, originator))
            .is_empty()
    );
    assert!(tracker.event(&started()).is_empty());
    tracker
}

#[test]
fn interactive_codex_binds_current_tui_sessions_through_user_message_items() -> TestResult {
    let root = tempfile::tempdir()?;
    let cwd = std::fs::canonicalize(root.path())?;

    // The VS Code extension records the same source under its own originator.
    let mut extension = current_tracker(&cwd, "codex_vscode");
    assert!(extension.event(&prompt_item("task")).is_empty());
    assert!(!extension.bound);

    let mut tracker = current_tracker(&cwd, "codex-tui");
    // The prompt is echoed as a user-role response item; only the event binds.
    let echo = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":"task"}]}});
    assert!(tracker.event(&echo).is_empty());
    assert!(matches!(
        tracker.event(&prompt_item("task")).as_slice(),
        [
            output::Observation::Session(_),
            output::Observation::Started
        ]
    ));
    // Completed agent messages and commands during the turn are not new input.
    for kind in ["Reasoning", "CommandExecution", "AgentMessage"] {
        assert!(tracker.event(&item(kind)).is_empty(), "{kind}");
    }
    assert!(
        matches!(tracker.event(&complete("first", "done")).as_slice(), [output::Observation::Result { report, .. }] if report == "done")
    );

    // A different first prompt is someone else's session.
    let mut other = current_tracker(&cwd, "codex-tui");
    assert!(other.event(&prompt_item("other task")).is_empty());
    assert!(other.finished && !other.bound);

    // A second typed prompt in the bound turn is steering, as before.
    let mut steered = current_tracker(&cwd, "codex-tui");
    assert_eq!(steered.event(&prompt_item("task")).len(), 2);
    assert!(matches!(
        steered.event(&prompt_item("also this")).as_slice(),
        [output::Observation::Error(_)]
    ));
    Ok(())
}

#[test]
fn interactive_codex_observer_discovers_a_current_tui_rollout() -> TestResult {
    let root = tempfile::tempdir()?;
    let cwd = std::fs::canonicalize(root.path())?;
    let home = root.path().join("codex");
    let directory = home.join("sessions/2099/09/16");
    std::fs::create_dir_all(&directory)?;
    let id = "00000000-0000-4000-8000-000000000004";
    let path = directory.join(format!("rollout-2099-09-16T00-00-00-{id}.jsonl"));
    let command = SpawnConfig {
        cwd: Some(cwd.clone()),
        env: [("CODEX_HOME".into(), home.to_string_lossy().into_owned())].into(),
        ..SpawnConfig::default()
    };
    let mut observer = Observer::new(&command, "task")?;
    let mut writer = File::create(&path)?;
    for record in [
        tui_meta(id, &cwd, "codex-tui"),
        started(),
        prompt_item("task"),
    ] {
        writeln!(writer, "{record}")?;
    }
    assert!(
        matches!(observer.poll()?.as_slice(), [output::Observation::Session(found), output::Observation::Started] if found == id)
    );
    writeln!(writer, "{}", item("CommandExecution"))?;
    writeln!(writer, "{}", complete("first", "结果"))?;
    assert!(
        matches!(observer.poll()?.as_slice(), [output::Observation::Result { report, .. }] if report == "结果")
    );
    Ok(())
}
