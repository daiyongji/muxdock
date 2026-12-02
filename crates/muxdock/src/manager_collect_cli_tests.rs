use super::*;

fn arguments(root: &Path) -> Vec<OsString> {
    vec![
        MODE.into(),
        REGISTRY.into(),
        root.into(),
        MANAGER.into(),
        "manager-collection-fixture".into(),
        RUN.into(),
        "original run 青".into(),
    ]
}

#[test]
fn manager_collect_cli_preserves_existing_modes_and_requires_its_explicit_scope()
-> Result<(), Box<dyn std::error::Error>> {
    for args in [
        vec![],
        vec!["--computer-use-mcp".into()],
        vec!["--manager-session-probe".into()],
        vec![
            "--manager-read-mcp".into(),
            REGISTRY.into(),
            "existing".into(),
        ],
        vec![
            "--manager-planning-mcp".into(),
            MANAGER.into(),
            "manager-existing".into(),
        ],
    ] {
        assert_eq!(parse(&args), Ok(None));
    }
    let args = arguments(&std::env::temp_dir());
    let parsed = parse(&args)?;
    assert_eq!(
        parsed.as_ref().map(|config| &config.run_id),
        Some(&RunId("original run 青".into()))
    );
    for index in 0..args.len() {
        let mut invalid = args.clone();
        invalid.remove(index);
        assert!(parse(&invalid).is_err(), "missing argument {index}");
    }
    Ok(())
}

#[test]
fn manager_collect_cli_rejects_duplicate_mixed_and_malformed_reserved_options() {
    let valid = arguments(&std::env::temp_dir());
    for extra in [
        MODE,
        REGISTRY,
        MANAGER,
        RUN,
        "--manager-read-mcp",
        "--manager-planning-mcp",
        "--computer-use-mcp",
        "--manager-session-probe",
        "--isolated-gui-root",
        "--latest",
        "--receipt-root",
        "--",
        "unexpected",
    ] {
        let mut args = valid.clone();
        args.push(extra.into());
        assert!(parse(&args).is_err(), "accepted {extra}");
        args.rotate_right(1);
        assert!(parse(&args).is_err(), "accepted prefix {extra}");
    }
    for option in [
        "--manager-collect",
        "--manager-collect-receipts=true",
        "--manager-collection",
        "--manager-collectreceipt",
        "--manager-run-id=run",
        "--manager-run-other",
    ] {
        assert!(parse(&[option.into()]).is_err());
    }
}

#[test]
fn manager_collect_cli_validates_exact_bounded_ids_and_absolute_registry() {
    let mut args = arguments(&std::env::temp_dir());
    for id in [
        String::new(),
        " ".into(),
        "nul\0id".into(),
        "x".repeat(MAX_RUN_ID_BYTES + 1),
    ] {
        args[6] = id.into();
        assert!(parse(&args).is_err());
    }
    args[6] = "x".repeat(MAX_RUN_ID_BYTES).into();
    assert!(parse(&args).is_ok());
    args[2] = "relative".into();
    assert!(parse(&args).is_err());
    args[2] = std::env::temp_dir().into_os_string();
    for id in ["../manager-outside", "manager-UPPER", "manager-", ""] {
        args[4] = id.into();
        assert!(parse(&args).is_err());
    }
}

#[test]
fn manager_collect_cli_unknown_scope_open_creates_no_records()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let config = parse(&arguments(directory.path()))?.ok_or("config missing")?;
    assert!(config.open().is_err());
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    Ok(())
}

#[test]
fn manager_collect_cli_output_failure_is_an_error_and_file_details_are_not_exposed() {
    struct FailedOutput;
    impl Write for FailedOutput {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("closed pipe"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert!(write_result(&json!({"collection_only":true}), &mut FailedOutput).is_err());
    let result = messages(Err(MessageIntakeError {
        progress: MessageCollection {
            accepted: 1,
            audited: 0,
            next_sequence: Some(2),
        },
        cause: ManagerStoreError::Format("private fixture body or path".into()),
    }));
    assert_eq!(result["accepted"], 1);
    assert_eq!(result["next_sequence"], 2);
    assert_eq!(result["error"], "invalid_record");
    assert!(!result.to_string().contains("private fixture"));
    let result = notifications(Err(NotificationError {
        progress: NotificationCollection {
            created: 1,
            existing: 0,
            missing_receipts: 1,
        },
        cause: ManagerStoreError::Io(std::io::Error::other("private fixture path")),
    }));
    assert_eq!(result["created"], 1);
    assert_eq!(result["error"], "io");
}
