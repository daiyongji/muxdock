//! Startup and background-work policy for the isolated GUI scopes.
//!
//! This is application routing, not an operating-system sandbox. Explicit
//! unrelated file or desktop actions remain outside its validation contract.
//!
//! Three scopes: the user's normal app, the isolated GUI (ADR-0140: fresh app
//! storage, no terminals, no external work) and the UI test scope (ADR-0268:
//! fresh app storage, but real terminals, remote I/O and external work, so
//! Claude Code can drive a test instance).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use muxdock_platform::{InMemorySecretStore, SecretStore};

static UI_TEST: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    isolated: bool,
    ui_test: bool,
}

pub fn current() -> Policy {
    let isolated = muxdock_platform::app_scope::is_isolated();
    Policy {
        isolated,
        ui_test: isolated && UI_TEST.load(Ordering::Relaxed),
    }
}

/// Selects the UI test scope. Only meaningful after the isolated root is
/// installed; a normal process ignores it.
pub fn enable_ui_test() {
    UI_TEST.store(true, Ordering::Relaxed);
}

impl Policy {
    pub const fn ui_test(self) -> bool {
        self.ui_test
    }

    /// Background reads, polls and network work on the user's behalf.
    pub const fn external_work(self) -> bool {
        !self.isolated || self.ui_test
    }

    /// Terminal and Agent sessions, and the remote I/O they need (SSH status,
    /// helper, transcript and history reads).
    pub const fn live_sessions(self) -> bool {
        !self.isolated || self.ui_test
    }

    pub const fn automatic_updates(self, configured: bool) -> bool {
        !self.isolated && configured
    }

    pub const fn restore_on_open(self, main_window: bool, disabled_by_env: bool) -> bool {
        !self.isolated && main_window && !disabled_by_env
    }

    /// Resume the Agent tabs open at the end of the last run (ADR-0299).
    /// The UI test scope does too: its storage is fresh unless a test reuses
    /// it to check this restore.
    pub const fn restore_sessions_on_open(self, disabled_by_env: bool) -> bool {
        self.live_sessions() && !disabled_by_env
    }

    /// A stale deferred restore cannot survive an isolated scale event.
    pub fn take_restore<T: Copy + PartialEq>(self, pending: &mut Option<T>, window: T) -> bool {
        if self.isolated {
            *pending = None;
            return false;
        }
        if *pending == Some(window) {
            *pending = None;
            return true;
        }
        false
    }

    /// The user backend factory is lazy: an isolated process never creates it.
    pub fn credentials(
        self,
        user_backend: impl FnOnce() -> Arc<dyn SecretStore>,
    ) -> Arc<dyn SecretStore> {
        if self.isolated {
            Arc::new(InMemorySecretStore::new())
        } else {
            user_backend()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const USER: Policy = Policy {
        isolated: false,
        ui_test: false,
    };
    const ISOLATED: Policy = Policy {
        isolated: true,
        ui_test: false,
    };
    const UI_TEST_SCOPE: Policy = Policy {
        isolated: true,
        ui_test: true,
    };

    #[test]
    fn ui_test_scope_runs_sessions_and_external_work_but_never_updates_or_restores() {
        assert!(UI_TEST_SCOPE.ui_test());
        assert!(UI_TEST_SCOPE.external_work());
        assert!(UI_TEST_SCOPE.live_sessions());
        for configured in [false, true] {
            assert!(!UI_TEST_SCOPE.automatic_updates(configured));
            for main_window in [false, true] {
                assert!(!UI_TEST_SCOPE.restore_on_open(main_window, configured));
            }
        }
        assert!(!USER.ui_test());
        assert!(!ISOLATED.ui_test());
    }

    #[test]
    fn open_agent_tabs_come_back_wherever_sessions_run() {
        assert!(USER.restore_sessions_on_open(false));
        assert!(UI_TEST_SCOPE.restore_sessions_on_open(false));
        assert!(!ISOLATED.restore_sessions_on_open(false));
        for policy in [USER, UI_TEST_SCOPE, ISOLATED] {
            assert!(
                !policy.restore_sessions_on_open(true),
                "the env switch turns it off"
            );
        }
    }

    #[test]
    fn isolated_policy_blocks_external_work_updates_and_restore() {
        let isolated = Policy {
            isolated: true,
            ui_test: false,
        };
        assert!(!isolated.external_work());
        assert!(!isolated.live_sessions());
        for configured in [false, true] {
            assert!(!isolated.automatic_updates(configured));
            for main_window in [false, true] {
                assert!(!isolated.restore_on_open(main_window, configured));
            }
        }
        let user = Policy {
            isolated: false,
            ui_test: false,
        };
        assert!(user.external_work());
        assert!(user.live_sessions());
        assert!(user.automatic_updates(true));
        assert!(!user.automatic_updates(false));
        assert!(user.restore_on_open(true, false));
        assert!(!user.restore_on_open(false, false));
        assert!(!user.restore_on_open(true, true));
    }

    #[test]
    fn isolated_scale_discards_restore_while_user_scale_consumes_matching_window_once() {
        let mut pending = Some(41);
        assert!(!ISOLATED.take_restore(&mut pending, 7));
        assert_eq!(pending, None);
        pending = Some(41);
        assert!(!UI_TEST_SCOPE.take_restore(&mut pending, 7));
        assert_eq!(pending, None);
        let user = USER;
        pending = Some(41);
        assert!(!user.take_restore(&mut pending, 7));
        assert_eq!(pending, Some(41));
        assert!(user.take_restore(&mut pending, 41));
        assert!(!user.take_restore(&mut pending, 41));
        assert_eq!(pending, None);
    }

    #[test]
    fn credential_selection_never_constructs_user_backend_in_isolation()
    -> Result<(), Box<dyn std::error::Error>> {
        let calls = Cell::new(0);
        let user: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        user.set("provider:fixture", "user fixture")?;
        let ui_test = UI_TEST_SCOPE.credentials(|| {
            calls.set(calls.get() + 1);
            Arc::clone(&user)
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(ui_test.get("provider:fixture")?, None);
        let isolated = ISOLATED.credentials(|| {
            calls.set(calls.get() + 1);
            Arc::clone(&user)
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(isolated.get("provider:fixture")?, None);
        let selected = USER.credentials(|| {
            calls.set(calls.get() + 1);
            Arc::clone(&user)
        });
        assert_eq!(calls.get(), 1);
        assert!(Arc::ptr_eq(&selected, &user));
        assert_eq!(
            selected.get("provider:fixture")?.as_deref(),
            Some("user fixture")
        );
        Ok(())
    }

    #[test]
    fn cloned_isolated_credentials_share_worker_changes_without_cross_scope_leaks()
    -> Result<(), Box<dyn std::error::Error>> {
        let make = || -> Arc<dyn SecretStore> { Arc::new(InMemorySecretStore::new()) };
        let policy = ISOLATED;
        let store = policy.credentials(make);
        let separate = policy.credentials(make);
        store.set("invite:fixture", "initial")?;
        let worker = Arc::clone(&store);
        std::thread::spawn(move || -> Result<(), muxdock_platform::SecretError> {
            assert_eq!(worker.get("invite:fixture")?.as_deref(), Some("initial"));
            worker.set("invite:fixture", "updated")
        })
        .join()
        .map_err(|_| "credential worker panicked")??;
        assert_eq!(store.get("invite:fixture")?.as_deref(), Some("updated"));
        assert_eq!(separate.get("invite:fixture")?, None);
        Arc::clone(&store).delete("invite:fixture")?;
        assert_eq!(store.get("invite:fixture")?, None);
        Ok(())
    }
}
