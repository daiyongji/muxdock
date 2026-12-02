//! Deterministic synthetic transport checks. No Agent, process, editor lease or
//! native consumption evidence is constructed by this fixture.
use super::*;
use crate::pty::{Pty, PtyError};
use muxdock_core::MutexExt;
use muxdock_core::vt::{ScreenBuffer, ScreenSize};
use std::io::Read;

#[derive(Default)]
struct Probe {
    next_wait: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
    waits: usize,
    exited: bool,
}
struct SyntheticPty(Arc<Mutex<Probe>>);
impl Pty for SyntheticPty {
    fn resize(&mut self, _: PtySize) -> Result<(), PtyError> {
        Ok(())
    }
    fn writer(&self) -> Box<dyn Write + Send> {
        Box::new(io::sink())
    }
    fn reader(&self) -> Box<dyn Read + Send> {
        Box::new(io::empty())
    }
    fn kill(&mut self) -> Result<(), PtyError> {
        self.0.lock_or_recover().exited = true;
        Ok(())
    }
    fn try_wait(&mut self) -> Result<bool, PtyError> {
        let (next, exited) = {
            let mut probe = self.0.lock_or_recover();
            probe.waits += 1;
            (probe.next_wait.take(), probe.exited)
        };
        if let Some(next) = next {
            next().map_err(|error| PtyError::Io(error.to_string()))?;
        }
        Ok(exited)
    }
    fn exit_code(&mut self) -> Option<i32> {
        None
    }
    fn process_id(&self) -> Option<u32> {
        Some(42)
    }
    fn arm_exit_watcher(&mut self, _: Box<dyn FnOnce() + Send>) -> Result<(), PtyError> {
        Err(PtyError::Io("synthetic fixture has no process".into()))
    }
}
#[derive(Default)]
struct Trace {
    bytes: Vec<u8>,
    phases: Vec<InputPhase>,
}
struct Writer {
    trace: Arc<Mutex<Trace>>,
    store: FileManagerWorkspaces,
    target: DispatchTarget,
}
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        assert!(matches!(
            self.store.locked(&self.target.manager_id),
            Err(ManagerStoreError::Busy)
        ));
        let saved = self
            .store
            .load(&self.target.manager_id)
            .map_err(io::Error::other)?;
        let phase = saved.ledger().runs()[&self.target.run.run_id]
            .native_input
            .as_ref()
            .ok_or_else(|| io::Error::other("write preceded the durable input phase"))?
            .phase;
        assert!(matches!(
            phase,
            InputPhase::Writing | InputPhase::Submitting
        ));
        let mut trace = self.trace.lock_or_recover();
        trace.bytes.extend_from_slice(bytes);
        trace.phases.push(phase);
        drop(trace);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct Harness {
    session: Arc<LocalClaudeSession>,
    probe: Arc<Mutex<Probe>>,
    trace: Arc<Mutex<Trace>>,
}
impl Harness {
    fn new(f: &Fixture) -> Result<Self, Box<dyn std::error::Error>> {
        let run = f.run()?;
        let inbox = f.inbox()?;
        let directory = VerifiedLocalDirectory::capture(Path::new(&run.location.directory))?;
        let manifest = f.dir.path().join("synthetic-manifest.json");
        fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({
                "pid":42, "sessionId":run.session.native_session_id,
                "cwd":directory.identity().canonical_at_claim, "updatedAt":2,
            }))?,
        )?;
        let probe = Arc::new(Mutex::new(Probe::default()));
        let trace = Arc::new(Mutex::new(Trace::default()));
        let guard = BindingGuard {
            pty: Arc::new(Mutex::new(Box::new(SyntheticPty(Arc::clone(&probe))))),
            manifest,
            pid: 42,
            session_id: run
                .session
                .native_session_id
                .clone()
                .ok_or("fixture UUID missing")?,
            directory: PathBuf::from(&directory.identity().canonical_at_claim),
            directory_object: directory.identity().object.clone(),
            launched_ms: 1,
        };
        let raw: RawWriter = Arc::new(Mutex::new(Box::new(Writer {
            trace: Arc::clone(&trace),
            store: f.store.clone(),
            target: f.target.clone(),
        })));
        let terminal = Arc::new(Mutex::new(TerminalState::new(ScreenBuffer::new(
            ScreenSize { cols: 80, rows: 24 },
        ))));
        let binding = InputBinding {
            location: run.location,
            session: run.session,
        };
        let hooks = ClaudeHooks::start(binding.clone(), &f.target, inbox.directory())?;
        let require_binding = Arc::new(AtomicBool::new(true));
        let record_path = f
            .store
            .locked(&f.target.manager_id)?
            .record_path()
            .to_owned();
        let session = Arc::new(LocalClaudeSession {
            input: ControlledInput::new_owned(
                binding,
                NativeWriter {
                    raw: Arc::clone(&raw),
                    guard: guard.clone(),
                    require_binding: Arc::clone(&require_binding),
                },
                &f.target,
                &record_path,
            ),
            _transport: OwnedNativeTransport {
                guard: guard.clone(),
                raw,
                terminal: Arc::clone(&terminal),
            },
            guard,
            terminal,
            require_binding,
            messages: Mutex::new(inbox.message_collector()),
            inbox,
            hooks,
            target: f.target.clone(),
        });
        Ok(Self {
            session,
            probe,
            trace,
        })
    }
    fn bytes(&self) -> Vec<u8> {
        self.trace.lock_or_recover().bytes.clone()
    }
    fn waits(&self) -> usize {
        self.probe.lock_or_recover().waits
    }
    fn require_locked_observation(&self, f: &Fixture, fail_reader: bool) {
        let session = Arc::downgrade(&self.session);
        let store = f.store.clone();
        let id = f.target.manager_id.clone();
        self.probe.lock_or_recover().next_wait = Some(Box::new(move || {
            let session = session
                .upgrade()
                .ok_or_else(|| io::Error::other("fixture owner dropped"))?;
            assert!(
                matches!(session.automatic_stamp(), Err(DispatchError::Busy)),
                "native source read occurred outside the input lock"
            );
            assert!(
                matches!(store.locked(&id), Err(ManagerStoreError::Busy)),
                "native source read occurred outside the original Manager lock"
            );
            let mut terminal = session.terminal.lock_or_recover();
            terminal.feed_output(b"\x1b[?2004h");
            if fail_reader {
                terminal.reader_error = Some("synthetic source lost".into());
            }
            drop(terminal);
            Ok(())
        }));
    }
    fn paste(&self, f: &Fixture, stamp: &ControlStamp) -> Result<InputPhase, DispatchError> {
        self.session
            .paste(&f.store, stamp, "synthetic host prerequisite", |text, _| {
                Ok(text.as_bytes().to_vec())
            })
    }
    fn fingerprint(&self, f: &Fixture) -> Result<(Vec<u8>, Vec<u8>), io::Error> {
        Ok((
            fs::read(
                f.store
                    .root()
                    .join(format!("{}.json", f.target.manager_id.as_str())),
            )?,
            self.bytes(),
        ))
    }
}

#[test]
fn manager_native_input_paste_observes_under_both_locks_and_uses_current_modes() -> TestResult {
    let f = Fixture::with_input("exact saved 青🙂\n")?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    h.require_locked_observation(&f, false);
    h.session.paste(
        &f.store,
        &stamp,
        "synthetic host prerequisite",
        |text, modes| {
            assert_eq!(text, "exact saved 青🙂\n");
            assert!(modes.bracketed_paste);
            Ok(text.as_bytes().to_vec())
        },
    )?;
    assert_eq!(h.bytes(), "exact saved 青🙂\n".as_bytes());
    assert_eq!(h.trace.lock_or_recover().phases, vec![InputPhase::Writing]);
    assert_eq!(
        f.run()?.native_input.ok_or("input phase missing")?.phase,
        InputPhase::Written
    );
    assert_eq!(h.session.inspect()?.editor, NativeEditorState::Unverified);
    Ok(())
}

#[test]
fn manager_native_input_consumption_observes_under_both_locks() -> TestResult {
    let f = Fixture::new()?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    h.paste(&f, &stamp)?;
    h.require_locked_observation(&f, false);
    h.session
        .confirm_consumed(&f.store, &stamp, "synthetic independent consumption")?;
    assert_eq!(
        f.run()?.native_input.ok_or("input phase missing")?.phase,
        InputPhase::Consumed
    );
    assert_eq!(h.bytes(), b"fixture-task");
    Ok(())
}

#[test]
fn manager_native_input_submit_observes_under_both_locks_before_submitting() -> TestResult {
    let f = Fixture::new()?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    h.paste(&f, &stamp)?;
    h.session
        .confirm_consumed(&f.store, &stamp, "synthetic independent consumption")?;
    h.require_locked_observation(&f, false);
    h.session.submit(&f.store, &stamp, |modes| {
        assert!(modes.bracketed_paste);
        assert_eq!(
            f.run()
                .map_err(io::Error::other)?
                .native_input
                .ok_or_else(|| io::Error::other("input phase missing"))?
                .phase,
            InputPhase::Consumed
        );
        Ok(vec![b'\r'])
    })?;
    assert_eq!(h.bytes(), b"fixture-task\r");
    assert_eq!(
        h.trace.lock_or_recover().phases,
        vec![InputPhase::Writing, InputPhase::Submitting]
    );
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_native_input_source_loss_leaves_each_preoperation_state_unchanged() -> TestResult {
    for stage in 0..3 {
        let f = Fixture::new()?;
        let h = Harness::new(&f)?;
        let stamp = h.session.automatic_stamp()?;
        if stage > 0 {
            h.paste(&f, &stamp)?;
        }
        if stage > 1 {
            h.session
                .confirm_consumed(&f.store, &stamp, "synthetic consumption")?;
        }
        let before = h.fingerprint(&f)?;
        h.require_locked_observation(&f, true);
        let result = match stage {
            0 => h.paste(&f, &stamp).map(|_| ()),
            1 => h
                .session
                .confirm_consumed(&f.store, &stamp, "synthetic consumption"),
            _ => h
                .session
                .submit(&f.store, &stamp, |_| Ok(vec![b'\r']))
                .map(|_| ()),
        };
        assert!(result.is_err());
        assert_eq!(h.fingerprint(&f)?, before);
    }
    Ok(())
}

#[test]
fn manager_native_input_manager_busy_skips_native_observation_for_all_stages() -> TestResult {
    let f = Fixture::new()?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    let before = h.fingerprint(&f)?;
    let _locked = f.store.locked(&f.target.manager_id)?;
    assert!(h.paste(&f, &stamp).is_err());
    assert!(
        h.session
            .confirm_consumed(&f.store, &stamp, "synthetic consumption")
            .is_err()
    );
    assert!(
        h.session
            .submit(&f.store, &stamp, |_| Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(h.waits(), 0, "a Busy Manager must stop before native I/O");
    assert_eq!(h.fingerprint(&f)?, before);
    Ok(())
}

#[test]
fn manager_native_input_revoked_generation_skips_native_observation() -> TestResult {
    let f = Fixture::new()?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    h.session.input.take_over()?;
    let before = h.fingerprint(&f)?;
    assert!(h.paste(&f, &stamp).is_err());
    assert!(
        h.session
            .confirm_consumed(&f.store, &stamp, "synthetic consumption")
            .is_err()
    );
    assert!(
        h.session
            .submit(&f.store, &stamp, |_| Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(h.waits(), 0);
    assert_eq!(h.fingerprint(&f)?, before);
    Ok(())
}

#[test]
fn manager_native_input_controller_busy_skips_nested_native_observation() -> TestResult {
    let f = Fixture::new()?;
    let h = Harness::new(&f)?;
    let stamp = h.session.automatic_stamp()?;
    h.session.paste(
        &f.store,
        &stamp,
        "synthetic host prerequisite",
        |text, _| {
            let before = h.waits();
            assert!(matches!(h.paste(&f, &stamp), Err(DispatchError::Busy)));
            assert!(matches!(
                h.session
                    .confirm_consumed(&f.store, &stamp, "synthetic consumption"),
                Err(DispatchError::Busy)
            ));
            assert!(matches!(
                h.session.submit(&f.store, &stamp, |_| Ok(vec![b'\r'])),
                Err(DispatchError::Busy)
            ));
            assert_eq!(h.waits(), before);
            Ok(text.as_bytes().to_vec())
        },
    )?;
    assert_eq!(h.bytes(), b"fixture-task");
    Ok(())
}

#[test]
fn manager_native_input_invalid_reclaim_skips_native_io_and_preserves_human_control() -> TestResult
{
    let f = Fixture::new()?;
    let mut h = Harness::new(&f)?;
    assert!(
        Arc::get_mut(&mut h.session)
            .ok_or("fixture runtime unexpectedly shared")?
            .reclaim_after_verification("already automatic")
            .is_err()
    );
    h.session.input.take_over()?;
    h.session.require_binding.store(false, Ordering::Release);
    assert!(
        Arc::get_mut(&mut h.session)
            .ok_or("fixture runtime unexpectedly shared")?
            .reclaim_after_verification("  ")
            .is_err()
    );
    assert_eq!(h.waits(), 0);
    assert!(!h.session.require_binding.load(Ordering::Acquire));
    assert!(h.session.automatic_stamp().is_err());
    assert!(h.bytes().is_empty());
    Ok(())
}
