use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::Bytes;

/// Process-wide accounting for retained sealed relay frames.
#[derive(Debug)]
pub struct RelayMemoryBudget {
    limit_bytes: usize,
    used_bytes: AtomicUsize,
}

impl RelayMemoryBudget {
    pub(crate) const fn new(limit_bytes: usize) -> Self {
        Self {
            limit_bytes,
            used_bytes: AtomicUsize::new(0),
        }
    }

    pub(crate) fn try_reserve(self: &Arc<Self>, bytes: usize) -> Option<RelayMemoryReservation> {
        let mut current = self.used_bytes.load(Ordering::Acquire);
        loop {
            let next = current.checked_add(bytes)?;
            if next > self.limit_bytes {
                return None;
            }
            match self.used_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(RelayMemoryReservation {
                        budget: Arc::clone(self),
                        bytes,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    pub(crate) fn available_bytes(&self) -> usize {
        self.limit_bytes
            .saturating_sub(self.used_bytes.load(Ordering::Acquire))
    }

    pub(crate) fn used_bytes(&self) -> usize {
        self.used_bytes.load(Ordering::Acquire)
    }
}

pub struct RelayMemoryReservation {
    budget: Arc<RelayMemoryBudget>,
    bytes: usize,
}

impl Drop for RelayMemoryReservation {
    fn drop(&mut self) {
        let previous = self
            .budget
            .used_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
        debug_assert!(previous >= self.bytes);
    }
}

/// One sealed frame whose retained allocation is charged exactly once.
#[derive(Clone)]
pub struct RelayFrame {
    bytes: Bytes,
    _reservation: Arc<RelayMemoryReservation>,
}

impl RelayFrame {
    pub(crate) fn try_new(bytes: Bytes, budget: &Arc<RelayMemoryBudget>) -> Option<Self> {
        let reservation = budget.try_reserve(bytes.len())?;
        Some(Self {
            bytes,
            _reservation: Arc::new(reservation),
        })
    }

    pub(crate) const fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    pub(crate) const fn len(&self) -> usize {
        self.bytes.len()
    }
}

impl fmt::Debug for RelayFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayFrame")
            .field("bytes_len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for RelayFrame {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for RelayFrame {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_rejects_overcommit_and_releases_on_drop() -> Result<(), &'static str> {
        let budget = Arc::new(RelayMemoryBudget::new(8));
        let first = budget
            .try_reserve(5)
            .ok_or("the first reservation must fit")?;
        assert_eq!(budget.used_bytes(), 5);
        assert!(budget.try_reserve(4).is_none());
        drop(first);
        assert_eq!(budget.used_bytes(), 0);
        assert!(budget.try_reserve(8).is_some());
        Ok(())
    }

    #[test]
    fn cloned_frame_holds_one_reservation_until_last_reference() -> Result<(), &'static str> {
        let budget = Arc::new(RelayMemoryBudget::new(16));
        let frame = RelayFrame::try_new(Bytes::from_static(b"sealed"), &budget)
            .ok_or("the test frame must fit")?;
        let clone = frame.clone();
        assert_eq!(budget.used_bytes(), 6);
        drop(frame);
        assert_eq!(budget.used_bytes(), 6);
        drop(clone);
        assert_eq!(budget.used_bytes(), 0);
        Ok(())
    }

    #[test]
    fn relay_frame_debug_redacts_bytes() -> Result<(), &'static str> {
        let budget = Arc::new(RelayMemoryBudget::new(16));
        let frame = RelayFrame::try_new(Bytes::from_static(b"secret"), &budget)
            .ok_or("the test frame must fit")?;
        let rendered = format!("{frame:?}");
        assert!(rendered.contains("bytes_len"));
        assert!(!rendered.contains("secret"));
        Ok(())
    }
}
