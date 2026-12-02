//! Held non-Agent PTY validation of output ownership only.
use super::*;
use crate::manager_native_terminal::test_support::TestTerminal;
use muxdock_core::MutexExt;
use std::sync::{Arc, atomic::Ordering};

#[test]
fn manager_native_manager_mount_and_resize_keep_one_owned_output_and_original_journal() -> TestResult
{
    let f = Fixture::new()?;
    let owned = open_fixture(&f)?;
    await_binding(&f, &owned)?;
    let before = fs::read(f.path())?;
    let host = owned.mount_terminal(|parser| {
        assert!(matches!(
            f.store.locked(&f.id),
            Err(ManagerStoreError::Busy)
        ));
        TestTerminal::new(parser)
    })?;
    assert!(Arc::ptr_eq(
        &host.screen,
        &owned.transport.terminal.lock_or_recover().screen
    ));
    let called = Cell::new(false);
    assert!(
        owned
            .mount_terminal(|parser| {
                called.set(true);
                TestTerminal::new(parser)
            })
            .is_err()
    );
    assert!(!called.get());
    assert!(owned.resize_terminal(PtySize::new(91, 27))?);
    assert!(!owned.resize_terminal(PtySize::new(91, 27))?);
    assert!(
        owned
            .resize_terminal(PtySize { cols: 0, rows: 27 })
            .is_err()
    );
    assert_eq!(
        host.screen.lock_or_recover().size(),
        muxdock_core::vt::ScreenSize { cols: 91, rows: 27 }
    );
    fs::write(
        f.dir.path().join("render-request"),
        "\r\nmounted-output-🌐\r\n".as_bytes(),
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = owned.inspect()?;
        if host.feeds.load(Ordering::Relaxed) > 0 && view.screen.contains("mounted-output-🌐") {
            break;
        }
        if !view.alive || Instant::now() >= deadline {
            return Err("owned post-mount output missing".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read(f.path())?,
        before,
        "mount/resize/output must not alter budget, claim or journal"
    );
    fs::write(f.dir.path().join("exit-request"), b"exit own fixture")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while owned.inspect()?.alive {
        if Instant::now() >= deadline {
            return Err("own fixture exit not observed".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(owned.resize_terminal(PtySize::new(80, 24)).is_err());
    assert!(owned.mount_terminal(TestTerminal::new).is_err());
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert!(
        saved
            .ledger()
            .manager_session()
            .ok_or("Manager lost")?
            .exit_observed
    );
    assert_eq!(owned.inspect()?.editor, NativeEditorState::Unverified);
    Ok(())
}

#[test]
fn manager_native_manager_output_mount_rejects_copied_scope_before_factory() -> TestResult {
    let f = Fixture::new()?;
    let mut owned = open_fixture(&f)?;
    await_binding(&f, &owned)?;
    let copied = f.dir.path().join("copied-registry");
    fs::create_dir(&copied)?;
    fs::copy(f.path(), copied.join(format!("{}.json", f.id.as_str())))?;
    owned.store = FileManagerWorkspaces::at(copied);
    let called = Cell::new(false);
    assert!(
        owned
            .mount_terminal(|parser| {
                called.set(true);
                TestTerminal::new(parser)
            })
            .is_err()
    );
    assert!(!called.get());
    assert!(owned.resize_terminal(PtySize::new(91, 27)).is_err());
    owned.store = f.store;
    owned.mount_terminal(TestTerminal::new)?;
    Ok(())
}

#[test]
fn manager_native_manager_home_keeps_mcp_artifacts_local_and_registry_scope_shared() -> TestResult {
    use crate::manager_setup::{create_manager_in_directory, prepare_create};
    let mut f = Fixture::new()?;
    let workspace = f.dir.path().join("manager-home");
    let intent = prepare_create(
        ManagerSettings {
            name: "native home".into(),
            workspace: workspace.clone(),
            agent: Agent::ClaudeCode,
        },
        vec![],
        None,
    )?;
    f.id = create_manager_in_directory(&f.store, &intent)?.manager_id;
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![],
    };
    f.store.revise(
        &f.id,
        0,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(1),
        }],
        &catalog,
    )?;
    let index_path = f.path();
    let index = fs::read(&index_path)?;
    let owned = open_fixture(&f)?;
    let view = await_binding(&f, &owned)?;
    let config = workspace
        .join(".muxdock/native-manager")
        .join(&view.session.native_session_id)
        .join("mcp.json");
    assert!(config.is_file());
    assert!(!f.store.root().join("native-manager").exists());
    let value: serde_json::Value = serde_json::from_slice(&fs::read(config)?)?;
    assert_eq!(
        value["mcpServers"]["muxdock-manager"]["args"][2],
        fs::canonicalize(f.store.root())?
            .to_str()
            .ok_or("registry path")?
    );
    assert_eq!(fs::read(index_path)?, index);
    assert!(workspace.join(".muxdock/manager.json").is_file());
    assert_eq!(f.store.load(&f.id)?.local_native_launch_attempts(), 1);
    Ok(())
}
