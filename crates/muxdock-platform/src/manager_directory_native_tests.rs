//! The owned Rust/ConPTY fixture reads the journal before any user input.
//! This is a real child and filesystem check, not a real Agent acceptance.

use super::*;
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace};
use serde::Serialize;
use std::time::{Duration, Instant};

const DIRECTORY_CHILD_MARKER: &str = "MUXDOCK_DIRECTORY_START_FIXTURE";
const DIRECTORY_CHILD_ROOT: &str = "MUXDOCK_DIRECTORY_START_FIXTURE_ROOT";
const DIRECTORY_CHILD_TEST: &str =
    "manager_native_session::tests::directory_tests::manager_directory_start_fixture_child";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryFixtureRequest {
    version: u32,
    manager_id: ManagerId,
    manager_record: PathBuf,
    run: RunRef,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryStartProof {
    version: u32,
    journal_version: u32,
    matching_start_decisions: usize,
    canonical_at_claim: String,
}

#[test]
fn manager_directory_native_child_observes_reservation_before_start_and_exit_keeps_it() -> TestResult
{
    let f = Fixture::new()?;
    let session = open_directory_fixture(&f)?;
    let child = Arc::clone(&session.guard.pty);
    let observation_started = Instant::now();
    let deadline = observation_started + Duration::from_secs(5);
    let proof_path = f.dir.path().join("directory-start-proof.json");
    let proof: DirectoryStartProof = loop {
        if let Some(bytes) = read_receipt(&proof_path)? {
            break serde_json::from_slice(&bytes)?;
        }
        if Instant::now() >= deadline || !session.guard.alive()? {
            let observation = session.inspect().map(|view| {
                format!(
                    "alive={}, output_bytes={}, reader_error={:?}, screen={:?}",
                    view.alive, view.output_bytes, view.reader_error, view.screen
                )
            });
            return Err(format!(
                "owned fixture did not publish its start-time directory observation; elapsed={:?}, deadline_reached={}, observation={observation:?}",
                observation_started.elapsed(), Instant::now() >= deadline
            ).into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    eprintln!(
        "owned directory start proof observed after {:?}",
        observation_started.elapsed()
    );
    assert_eq!(proof.version, 1);
    assert_eq!(proof.journal_version, 12);
    assert_eq!(proof.matching_start_decisions, 1);
    let before = f.run()?;
    let identity = before
        .local_directory
        .as_ref()
        .ok_or("missing reserved directory")?;
    assert_eq!(proof.canonical_at_claim, identity.canonical_at_claim);
    assert_eq!(
        VerifiedLocalDirectory::capture(Path::new(&before.location.directory))?.identity(),
        identity
    );
    assert!(before.native_launch_attempted);
    assert!(before.native_input.is_none() && !before.started && before.stopped_evidence.is_none());

    drop(session);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child
            .lock()
            .map_err(|_| "owned child lock poisoned")?
            .try_wait()?
        {
            break;
        }
        if Instant::now() >= deadline {
            return Err("owned fixture exit was not observed before deadline".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        f.run()?,
        before,
        "child exit must not release the directory or accept the Task"
    );
    // The real owned runtime is gone. Recovery reaches the saved original
    // directory without a root argument and leaves the same claim and Run.
    let reopened =
        NativeReceiptInbox::reopen_registered(&f.store, &f.target.manager_id, &f.target.run)?;
    assert_eq!(reopened.collect(&f.store)?, 0);
    assert_eq!(f.run()?, before);
    assert!(f.failed_launch().is_err());
    assert_eq!(f.run()?, before);
    Ok(())
}

fn open_directory_fixture(f: &Fixture) -> Result<LocalClaudeSession, Box<dyn std::error::Error>> {
    let config = f.dir.path().join("directory-native-config");
    fs::create_dir(&config)?;
    let root = fs::canonicalize(f.dir.path())?;
    let request = DirectoryFixtureRequest {
        version: 1,
        manager_id: f.target.manager_id.clone(),
        manager_record: f
            .store
            .root()
            .join(format!("{}.json", f.target.manager_id.as_str())),
        run: f.target.run.clone(),
    };
    crate::manager_store::write_document(
        &root.join("directory-fixture-request.json"),
        &request,
        true,
    )?;
    let program = std::env::current_exe()?;
    let command = SpawnConfig {
        program: program
            .to_str()
            .ok_or("fixture executable path is not UTF-8")?
            .into(),
        // launch_hooks and --session-id append their ordinary native arguments.
        // Libtest accepts the tokens after -- as exact positional test filters;
        // only this named entry can match. No other ignored test is selected.
        args: vec![
            "--exact".into(),
            DIRECTORY_CHILD_TEST.into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--".into(),
        ],
        env: std::collections::HashMap::from([
            (
                DIRECTORY_CHILD_MARKER.into(),
                "owned-directory-start-v1".into(),
            ),
            (
                DIRECTORY_CHILD_ROOT.into(),
                root.to_str().ok_or("fixture root is not UTF-8")?.into(),
            ),
        ]),
        ..SpawnConfig::default()
    };
    LocalClaudeSession::open_with_command(
        &f.store,
        &f.target,
        &f.catalog,
        &root.join("receipts"),
        PtySize::new(120, 30),
        command,
        &config,
    )
    .map_err(Into::into)
}

/// Internal child entry, not an Agent opt-in or a standalone passing test.
/// The parent supplies its own absolute temporary root and retains the child
/// handle. After publishing proof, park until the parent's bounded drop/kill.
#[test]
#[ignore = "internal owned Rust fixture; executed only by its directory parent test"]
fn manager_directory_start_fixture_child() -> TestResult {
    let root = directory_child_root()?;
    let request: DirectoryFixtureRequest =
        crate::manager_store::read_document(&root.join("directory-fixture-request.json"))?;
    if request.version != 1
        || !request.manager_record.is_absolute()
        || !fs::canonicalize(
            request
                .manager_record
                .parent()
                .ok_or("record parent missing")?,
        )?
        .starts_with(&root)
    {
        return Err("fixture record escaped its explicit root".into());
    }
    // Read once, before any input or secondary action. Parse both version and
    // validated Manager state from this exact bounded record snapshot.
    let document: serde_json::Value = crate::manager_store::read_document(&request.manager_record)?;
    let journal_version = u32::try_from(
        document["ledger"]["version"]
            .as_u64()
            .ok_or("journal version missing")?,
    )?;
    let manager: ManagerWorkspace = serde_json::from_value(document)?;
    if manager.id() != &request.manager_id {
        return Err("fixture Manager identity mismatch".into());
    }
    let run = manager
        .ledger()
        .runs()
        .get(&request.run.run_id)
        .ok_or("fixture Run missing")?;
    if run.task_revision != request.run.task_revision
        || run.session.launch_id != request.run.launch_id
    {
        return Err("fixture original Run reference mismatch".into());
    }
    validate_directory_child_arguments(&root, run)?;
    let matches: Vec<_> = manager
        .ledger()
        .history()
        .iter()
        .filter(|decision| {
            let binds = decision
                .changes
                .iter()
                .filter(|change| {
                    matches!(change,
            Change::BindLocalDirectory { run, .. } if run == &request.run)
                })
                .count();
            let starts = decision
                .changes
                .iter()
                .filter(|change| {
                    matches!(change,
            Change::BeginNativeLaunch { run } if run == &request.run)
                })
                .count();
            binds == 1 && starts == 1
        })
        .collect();
    if journal_version != 12 || matches.len() != 1 || matches[0].changes.len() != 3 {
        return Err("fixture did not observe one exact atomic directory/start decision".into());
    }
    let identity = matches[0]
        .changes
        .iter()
        .find_map(|change| match change {
            Change::BindLocalDirectory { run, identity } if run == &request.run => Some(identity),
            _ => None,
        })
        .ok_or("fixture directory binding missing")?;
    verify_fixture_receipt_location(&request, run)?;
    let cwd = fs::canonicalize(std::env::current_dir()?)?;
    if !cwd.starts_with(&root)
        || cwd != Path::new(&identity.canonical_at_claim)
        || run.local_directory.as_ref() != Some(identity)
        || !run.native_launch_attempted
        || run.native_input.is_some()
        || run.started
        || run.stopped_evidence.is_some()
    {
        return Err("fixture startup cwd or untouched Run state mismatch".into());
    }
    let actual = VerifiedLocalDirectory::capture(&cwd)?;
    if actual.identity() != identity {
        return Err("fixture startup directory object mismatch".into());
    }
    let proof = DirectoryStartProof {
        version: 1,
        journal_version,
        matching_start_decisions: matches.len(),
        canonical_at_claim: identity.canonical_at_claim.clone(),
    };
    // A synced, no-clobber atomic publication. No screen prefix, Enter, hooks,
    // native editor operation or model claim is used as a proof source.
    crate::manager_store::write_document(&root.join("directory-start-proof.json"), &proof, true)?;
    loop {
        std::thread::park();
    }
}

fn verify_fixture_receipt_location(request: &DirectoryFixtureRequest, run: &Run) -> TestResult {
    let location = run
        .receipt_location
        .as_ref()
        .ok_or("fixture receipt intent missing before spawn")?;
    if location.created.is_none()
        || Path::new(&location.intent.manager_record_path)
            != fs::canonicalize(&request.manager_record)?
    {
        return Err("fixture receipt creation was not committed before spawn".into());
    }
    // The parent may still hold the Manager lock during spawn. Inspect only the
    // already committed original snapshot and actual directory objects here.
    let receipt_root = crate::manager_receipt_directory::ReceiptDirectory::capture(Path::new(
        &location.intent.root.canonical_at_claim,
    ))?;
    let leaf = receipt_root.child(location.intent.leaf_name.as_ref())?;
    if receipt_root.identity() != &location.intent.root
        || Some(leaf.identity()) != location.created.as_ref()
    {
        return Err("fixture receipt directory identity mismatch before input".into());
    }
    Ok(())
}

fn directory_child_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if std::env::var(DIRECTORY_CHILD_MARKER).as_deref() != Ok("owned-directory-start-v1") {
        return Err("directory fixture requires its explicit parent marker".into());
    }
    let root = PathBuf::from(std::env::var_os(DIRECTORY_CHILD_ROOT).ok_or("fixture root missing")?);
    if !root.is_absolute() || fs::canonicalize(&root)? != root {
        return Err("fixture requires its existing canonical temporary root".into());
    }
    Ok(root)
}

fn validate_directory_child_arguments(root: &Path, run: &Run) -> TestResult {
    let args: Vec<_> = std::env::args_os().collect();
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .ok_or("fixture argument boundary missing")?;
    let tail = &args[separator + 1..];
    if tail.len() != 4
        || tail[0] != "--settings"
        || tail[2] != "--session-id"
        || tail[3].to_str() != run.session.native_session_id.as_deref()
    {
        return Err("fixture did not receive the original native session argv".into());
    }
    let settings = fs::canonicalize(Path::new(&tail[1]))?;
    if !settings.starts_with(root) || !settings.is_file() {
        return Err("fixture settings path escaped the owned temporary root".into());
    }
    Ok(())
}
