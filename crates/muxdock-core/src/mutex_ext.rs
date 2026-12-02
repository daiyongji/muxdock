use std::sync::{Mutex, MutexGuard, PoisonError};

/// Extension trait for `Mutex` to provide ergonomic lock acquisition with poison recovery.
pub trait MutexExt<T> {
    /// Acquires the lock, recovering from poison if the previous holder panicked.
    ///
    /// This eliminates the boilerplate of `.lock().unwrap_or_else(PoisonError::into_inner)`.
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
