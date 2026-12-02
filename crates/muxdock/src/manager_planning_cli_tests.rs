use super::*;

use muxdock_core::manager::Agent;
use muxdock_core::manager_workspace::ManagerSettings;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn arguments(root: &std::path::Path, id: &str) -> Vec<OsString> {
    vec![
        PLANNING_ARG.into(),
        REGISTRY_ARG.into(),
        root.as_os_str().to_owned(),
        ID_ARG.into(),
        id.into(),
    ]
}

#[test]
fn manager_planning_cli_requires_separate_explicit_mode() {
    let args = arguments(&std::env::temp_dir(), "manager-planning");
    let scope = parse(&args).expect("valid").expect("scope");
    assert_eq!(scope.mode, Mode::Planning);
    for extra in [
        MODE_ARG,
        PLANNING_ARG,
        "--computer-use-mcp",
        "--manager-session-probe",
    ] {
        let mut mixed = args.clone();
        mixed.push(extra.into());
        assert!(parse(&mixed).is_err(), "mixed option {extra}");
        let mut prefixed = args.clone();
        prefixed.insert(0, extra.into());
        assert!(parse(&prefixed).is_err(), "prefixed mixed option {extra}");
    }
    for missing in 0..args.len() {
        let mut incomplete = args.clone();
        incomplete.remove(missing);
        assert!(parse(&incomplete).is_err());
    }
    for invalid in [
        "--manager-planning",
        "--manager-planning-mcp=true",
        "--manager-planning-unknown",
    ] {
        assert!(parse(&[invalid.into()]).is_err());
    }
}

#[test]
fn manager_planning_cli_reserved_prefix_survives_invalid_unicode_suffix() {
    for prefix in [
        "--manager-read-mcp",
        "--manager-planning-mcp",
        "--manager-registry=",
        "--manager-id=",
    ] {
        let mut bytes = prefix.as_bytes().to_vec();
        bytes.extend_from_slice(&[0xed, 0xa0, 0x80]);
        assert!(std::str::from_utf8(&bytes).is_err());
        assert!(is_reserved_bytes(&bytes));
    }
    assert!(!is_reserved_bytes(b"--ordinary-option"));
}

#[test]
fn manager_planning_cli_read_mode_never_opens_decision_access() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let store = FileManagerWorkspaces::at(temporary.path().join("registry"));
    let saved = store.create(ManagerSettings {
        name: "planning scope fixture".into(),
        workspace: temporary.path().join("workspace"),
        agent: Agent::ClaudeCode,
    })?;
    let record = store.root().join(format!("{}.json", saved.id().as_str()));
    let before = std::fs::read(&record)?;
    let modified = std::fs::metadata(&record)?.modified()?;
    let entries = std::fs::read_dir(store.root())?.count();
    let mut args = arguments(store.root(), saved.id().as_str());
    args[0] = MODE_ARG.into();
    let read = parse(&args)?.ok_or("scope missing")?.open()?;
    assert!(read.planning.is_none());
    args[0] = PLANNING_ARG.into();
    let planning = parse(&args)?.ok_or("scope missing")?.open()?;
    assert!(planning.planning.is_some());
    assert_eq!(std::fs::read(&record)?, before);
    assert_eq!(std::fs::metadata(&record)?.modified()?, modified);
    assert_eq!(std::fs::read_dir(store.root())?.count(), entries);
    Ok(())
}

#[test]
fn manager_planning_cli_open_failures_create_no_registry_or_manager() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let missing = temporary.path().join("missing");
    for path in [&missing, temporary.path()] {
        let args = arguments(path, "manager-missing");
        assert!(parse(&args)?.ok_or("scope missing")?.open().is_err());
        assert!(!missing.exists());
        assert_eq!(std::fs::read_dir(temporary.path())?.count(), 0);
    }
    Ok(())
}
