//! Startup and background-work policy for the isolated Manager GUI scope.
//!
//! This is application routing, not an operating-system sandbox. Explicit
//! unrelated file or desktop actions remain outside its validation contract.

use std::sync::Arc;

use muxdock_platform::{InMemorySecretStore, SecretStore};

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    isolated: bool,
}

pub fn current() -> Policy {
    Policy {
        isolated: muxdock_platform::app_scope::is_isolated(),
    }
}

impl Policy {
    pub const fn external_work(self) -> bool {
        !self.isolated
    }

    pub const fn automatic_updates(self, configured: bool) -> bool {
        self.external_work() && configured
    }

    pub const fn restore_on_open(self, main_window: bool, disabled_by_env: bool) -> bool {
        self.external_work() && main_window && !disabled_by_env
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

    #[test]
    fn isolated_policy_blocks_external_work_updates_and_restore() {
        let isolated = Policy { isolated: true };
        assert!(!isolated.external_work());
        for configured in [false, true] {
            assert!(!isolated.automatic_updates(configured));
            for main_window in [false, true] {
                assert!(!isolated.restore_on_open(main_window, configured));
            }
        }
        let user = Policy { isolated: false };
        assert!(user.external_work());
        assert!(user.automatic_updates(true));
        assert!(!user.automatic_updates(false));
        assert!(user.restore_on_open(true, false));
        assert!(!user.restore_on_open(false, false));
        assert!(!user.restore_on_open(true, true));
    }

    #[test]
    fn isolated_scale_discards_restore_while_user_scale_consumes_matching_window_once() {
        let mut pending = Some(41);
        assert!(!Policy { isolated: true }.take_restore(&mut pending, 7));
        assert_eq!(pending, None);
        let user = Policy { isolated: false };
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
        let isolated = Policy { isolated: true }.credentials(|| {
            calls.set(calls.get() + 1);
            Arc::clone(&user)
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(isolated.get("provider:fixture")?, None);
        let selected = Policy { isolated: false }.credentials(|| {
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
        let policy = Policy { isolated: true };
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
