//! Synthetic callback ordering, not accepted native editor evidence.
use super::*;
use muxdock_core::MutexExt;
use std::cell::Cell;

#[test]
fn manager_input_observer_failed_consumption_preserves_written_journal_and_bytes() -> TestResult {
    let f = Fixture::new("original input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let input = ControlledInput::new(f.binding.clone(), writer);
    let stamp = input.automatic_stamp()?;
    input.paste(&f.store, &f.target, &stamp, "synthetic ready", PLAIN)?;
    let path = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let before = fs::read(&path)?;
    let called = Cell::new(false);
    assert!(
        input
            .confirm_consumed_observed(&f.store, &f.target, &stamp, "synthetic consumption", || {
                called.set(true);
                assert!(matches!(input.take_over(), Err(DispatchError::Busy)));
                assert!(matches!(
                    f.store.locked(&f.target.manager_id),
                    Err(ManagerStoreError::Busy)
                ));
                Err(DispatchError::Blocked("synthetic observation lost"))
            })
            .is_err()
    );
    assert!(called.get());
    assert_eq!(fs::read(path)?, before);
    assert_eq!(bytes(&trace)?, b"original input");
    Ok(())
}

#[test]
fn manager_input_observer_failed_reclaim_keeps_human_generation_and_no_write() -> TestResult {
    let f = Fixture::new("original input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let input = ControlledInput::new(f.binding.clone(), writer);
    let old = input.automatic_stamp()?;
    input.take_over()?;
    let revoked = input.state.lock_or_recover().stamp.clone();
    let called = Cell::new(false);
    assert!(
        input
            .reclaim_observed("synthetic return", || {
                called.set(true);
                assert!(matches!(input.automatic_stamp(), Err(DispatchError::Busy)));
                assert!(matches!(
                    input.write_human(b"must queue"),
                    Err(DispatchError::Busy)
                ));
                Err(DispatchError::Blocked("synthetic source lost"))
            })
            .is_err()
    );
    assert!(called.get());
    assert!(!input.state.lock_or_recover().automatic);
    assert_eq!(input.state.lock_or_recover().stamp, revoked);
    assert!(bytes(&trace)?.is_empty());
    let returned = input.reclaim_observed("synthetic valid return", || {
        assert!(matches!(input.take_over(), Err(DispatchError::Busy)));
        Ok(())
    })?;
    assert_eq!(returned.generation, revoked.generation + 1);
    assert_eq!(input.automatic_stamp()?, returned);
    assert!(
        input
            .paste(&f.store, &f.target, &old, "stale", PLAIN)
            .is_err()
    );
    assert!(bytes(&trace)?.is_empty());
    Ok(())
}

#[test]
fn manager_input_observer_reclaim_admission_and_generation_overflow_skip_observer() -> TestResult {
    let f = Fixture::new("original input")?;
    let (writer, _) = TraceWriter::new(&f, Failure::None);
    let input = ControlledInput::new(f.binding, writer);
    let called = Cell::new(false);
    let observe = || {
        called.set(true);
        Ok(())
    };
    assert!(input.reclaim_observed("synthetic return", observe).is_err());
    input.take_over()?;
    assert!(input.reclaim_observed("  ", observe).is_err());
    input.state.lock_or_recover().stamp.generation = u64::MAX;
    assert!(input.reclaim_observed("synthetic return", observe).is_err());
    assert!(!called.get());
    let state = input.state.lock_or_recover();
    assert!(!state.automatic);
    assert_eq!(state.stamp.generation, u64::MAX);
    drop(state);
    Ok(())
}
