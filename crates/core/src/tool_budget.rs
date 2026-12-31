//! Shared pre-dispatch tool reservations for a parent kernel and its children.

use std::sync::Arc;
use std::sync::Mutex;

/// A conservative invocation allowance shared by related kernels. A batch and
/// all of its hooks reserve together; only confirmed non-dispatches can be refunded.
#[derive(Debug, Clone, Default)]
pub struct SharedToolBudget {
    limit: Option<u32>,
    state: Arc<Mutex<ReservationState>>,
}

#[derive(Debug, Default)]
struct ReservationState {
    consumed: u32,
    exhausted: bool,
}

impl SharedToolBudget {
    pub fn new(limit: Option<u32>) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// Atomically reserve the complete cost before any tool is dispatched.
    /// After denial, the family accepts no new reservations. Already admitted
    /// batches retain their allowance, including any still-running siblings.
    #[must_use]
    pub fn try_reserve(&self, count: u32) -> bool {
        let mut state = self.state.lock().expect("the tool budget lock is poisoned");
        let next = state.consumed.checked_add(count);
        if state.exhausted || next.is_none_or(|next| next > self.limit.unwrap_or(u32::MAX)) {
            state.exhausted = true;
            return false;
        }
        state.consumed = next.expect("the tool reservation was checked for overflow");
        true
    }

    pub fn release_unexecuted(&self, count: u32) {
        let mut state = self.state.lock().expect("the tool budget lock is poisoned");
        state.consumed = state.consumed.saturating_sub(count);
    }

    pub fn consumed(&self) -> u32 {
        self.state
            .lock()
            .expect("the tool budget lock is poisoned")
            .consumed
    }

    pub fn is_exhausted(&self) -> bool {
        self.state
            .lock()
            .expect("the tool budget lock is poisoned")
            .exhausted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_reservations_cannot_overspend_and_denial_is_sticky() {
        let budget = SharedToolBudget::new(Some(3));
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let budget = budget.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    budget.try_reserve(1)
                })
            })
            .collect();
        let successes = threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap().then_some(()))
            .count();
        assert_eq!(successes, 3);
        assert_eq!(budget.consumed(), 3);
        assert!(budget.is_exhausted());
        assert!(!budget.try_reserve(0));
    }

    #[test]
    fn a_batch_is_all_or_nothing_and_overflow_is_refused() {
        let budget = SharedToolBudget::new(Some(2));
        assert!(!budget.try_reserve(3));
        assert_eq!(budget.consumed(), 0);
        let unlimited = SharedToolBudget::default();
        assert!(unlimited.try_reserve(u32::MAX));
        assert!(!unlimited.try_reserve(1));
        assert_eq!(unlimited.consumed(), u32::MAX);
    }
}
