//! One opt-in acceptance of the new Manager actor path. Run only with the
//! parent's external 60-second process-tree deadline: synchronous filesystem,
//! PTY spawn/kill and terminal protocol I/O have no internal cancellation.
//! No prompt, Enter, permission response, editor key or MCP call is sent here.

use super::*;
use muxdock_core::manager_workspace::ManagerWorkspace;

type RealResult<T = ()> = Result<T, &'static str>;
const MCP_EXE: &str = "MUXDOCK_MANAGER_NATIVE_MCP_EXE";

#[test]
#[ignore = "Opt-in real Claude: new isolated Manager actor, no prompt or input; requires external 60s deadline"]
fn manager_native_manager_real_claude_binds_and_records_only_owned_child_exit() -> RealResult {
    let root = tempfile::Builder::new()
        .prefix("muxdock-manager-real-")
        .tempdir()
        .map_err(|_| "cannot create isolated evidence root")?
        .keep();
    eprintln!("owned Manager evidence root: {}", root.display());
    let result = real_actor(&root);
    let summary = serde_json::json!({
        "passed":result.is_ok(),"error":result.as_ref().err(),
        "scope":"one new real Claude Manager actor; no task input or MCP tool call",
        "all_activity_stopped":"unverified","evidence_root":root,
    });
    retain(&root, "result.json", &summary)?;
    result
}

struct RealFixture {
    store: FileManagerWorkspaces,
    before: ManagerWorkspace,
    target: ManagerSessionTarget,
    executable: PathBuf,
}

fn prepare(root: &Path) -> RealResult<RealFixture> {
    let executable =
        PathBuf::from(std::env::var_os(MCP_EXE).ok_or("MCP executable opt-in is missing")?);
    if !executable.is_absolute()
        || !executable.is_file()
        || !executable
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("muxdock.exe"))
    {
        return Err("MCP executable must be an existing absolute muxdock.exe");
    }
    let executable = fs::canonicalize(executable).map_err(|_| "cannot resolve MCP executable")?;
    let store = FileManagerWorkspaces::at(root.join("registry"));
    let manager = store
        .create(ManagerSettings {
            name: "isolated real Manager acceptance".into(),
            workspace: root.join("management"),
            agent: Agent::ClaudeCode,
        })
        .map_err(|error| {
            local_error(
                root,
                "create-error.txt",
                &error,
                "cannot create isolated Manager",
            )
        })?;
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        projects: vec![],
        ssh_hosts: vec![],
    };
    let before = store
        .revise(
            manager.id(),
            manager.revision(),
            &[WorkspaceChange::SetNativeLaunchBudget {
                budget: NativeLaunchBudget::Limited(1),
            }],
            &catalog,
        )
        .map_err(|error| {
            local_error(
                root,
                "budget-error.txt",
                &error,
                "cannot save isolated budget",
            )
        })?;
    let target = ManagerSessionTarget {
        manager_id: manager.id().clone(),
        configuration_revision: before.revision(),
        expected_ledger_revision: before.ledger().revision(),
    };
    retain(
        root,
        "before.json",
        &serde_json::to_value(&before).map_err(|_| "cannot encode initial state")?,
    )?;
    Ok(RealFixture {
        store,
        before,
        target,
        executable,
    })
}

fn real_actor(root: &Path) -> RealResult {
    let RealFixture {
        store,
        before,
        target,
        executable,
    } = prepare(root)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let owned = LocalManagerClaude::open(&store, &target, &executable, PtySize::new(120, 32))
        .map_err(|error| {
            local_error(
                root,
                "open-error.txt",
                &error,
                "real Manager open failed; attempt is retained",
            )
        })?;
    let bound = observe_binding(root, &owned, deadline);
    // Cleanup executes even if binding failed. Only the held child handle is
    // targeted; this is neither Ctrl+C nor a claim of whole-activity cessation.
    let exited = terminate_owned(root, &owned);
    let saved = store.load(&target.manager_id).map_err(|error| {
        local_error(
            root,
            "reopen-error.txt",
            &error,
            "cannot reopen retained Manager",
        )
    })?;
    retain(
        root,
        "after.json",
        &serde_json::to_value(&saved).map_err(|_| "cannot encode retained state")?,
    )?;
    let actor = saved
        .ledger()
        .manager_session()
        .ok_or("Manager attempt disappeared")?;
    let retained = actor.launch.session == owned.session
        && actor.child_pid == Some(owned.transport.guard.pid)
        && saved.local_native_launch_attempts() == 1
        && saved.ledger().goals().is_empty()
        && saved.ledger().tasks().is_empty()
        && saved.ledger().runs().is_empty()
        && saved.ledger().messages().messages().is_empty()
        && actor.launch.directory
            == *VerifiedLocalDirectory::capture(&before.settings().workspace)
                .map_err(|_| "original workspace could not be observed")?
                .identity();
    let retry_target = ManagerSessionTarget {
        manager_id: target.manager_id,
        configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
    };
    let second_rejected =
        LocalManagerClaude::open(&store, &retry_target, &executable, PtySize::new(120, 32)).map_or(
            true,
            |second| {
                drop(second);
                false
            },
        );
    retain(
        root,
        "checks.json",
        &serde_json::json!({
            "binding_observed":bound.is_ok(),"child_exit_observed":exited.is_ok(),
            "claim_and_budget_retained":retained,"second_open_rejected":second_rejected,
            "task_or_key_input_sent":false,"mcp_tool_calls_verified":false,"all_activity_stopped":"unverified",
        }),
    )?;
    bound?;
    exited?;
    if !retained || !second_rejected {
        return Err("retained claim, budget or no-reopen invariant failed");
    }
    Ok(())
}

fn observe_binding(root: &Path, owned: &LocalManagerClaude, deadline: Instant) -> RealResult {
    loop {
        if Instant::now() >= deadline {
            return Err("owned Manager binding remained unverified at 30s deadline");
        }
        let view = owned.inspect().map_err(|error| {
            local_error(
                root,
                "inspect-error.txt",
                &error,
                "owned Manager inspection failed",
            )
        })?;
        retain_view(root, "binding.json", &view)?;
        if Instant::now() >= deadline {
            return Err("owned Manager binding observation exceeded 30s deadline");
        }
        if view.binding_verified && view.observations.binding_recorded {
            if view.pid != owned.transport.guard.pid
                || view.session != owned.session
                || view.editor != NativeEditorState::Unverified
            {
                return Err("observed Manager identity/editor invariant failed");
            }
            eprintln!(
                "owned Manager bound: pid={}, binding_recorded=true",
                view.pid
            );
            return Ok(());
        }
        if !view.alive {
            return Err("owned Manager exited before binding");
        }
        if Instant::now() >= deadline {
            return Err("owned Manager binding remained unverified at 30s deadline");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn terminate_owned(root: &Path, owned: &LocalManagerClaude) -> RealResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    {
        let mut child = owned
            .transport
            .guard
            .pty
            .lock()
            .map_err(|_| "owned child lock failed")?;
        child.kill().map_err(|error| {
            local_error(
                root,
                "kill-error.txt",
                &error,
                "owned child termination request failed",
            )
        })?;
    }
    loop {
        if Instant::now() >= deadline {
            return Err("owned child exit unverified at 5s deadline");
        }
        let view = owned.inspect().map_err(|error| {
            local_error(
                root,
                "exit-inspect-error.txt",
                &error,
                "owned exit inspection failed",
            )
        })?;
        retain_view(root, "exit.json", &view)?;
        if Instant::now() >= deadline {
            return Err("owned child exit observation exceeded 5s deadline");
        }
        if !view.alive {
            if !view.observations.exit_recorded {
                return Err("direct-child exit was not saved");
            }
            eprintln!(
                "owned Manager exit observed: pid={}, limited_exit_recorded=true",
                view.pid
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("owned child exit unverified at 5s deadline");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn retain_view(root: &Path, name: &str, view: &ManagerSessionView) -> RealResult {
    // Raw screen text is retained only under this isolated evidence root. It
    // must not be copied into test stderr, user reports or shared documentation.
    let screen_name = if name == "binding.json" {
        "binding-screen.txt"
    } else {
        "exit-screen.txt"
    };
    fs::write(root.join(screen_name), &view.screen)
        .map_err(|_| "cannot retain bounded local screen")?;
    retain(
        root,
        name,
        &serde_json::json!({
            "session":view.session,"pid":view.pid,"alive":view.alive,
            "binding_verified":view.binding_verified,"binding_recorded":view.observations.binding_recorded,
            "exit_recorded":view.observations.exit_recorded,"binding_error":view.binding_error,
            "reader_error":view.reader_error,"output_bytes":view.output_bytes,
            "screen_truncated":view.screen_truncated,"editor":"unverified",
        }),
    )
}

fn retain(root: &Path, name: &str, value: &serde_json::Value) -> RealResult {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| "cannot encode local evidence")?;
    fs::write(root.join(name), bytes).map_err(|_| "cannot retain local evidence")
}

fn local_error(
    root: &Path,
    name: &str,
    error: &impl std::fmt::Display,
    safe: &'static str,
) -> &'static str {
    let _ = fs::write(root.join(name), error.to_string());
    safe
}
