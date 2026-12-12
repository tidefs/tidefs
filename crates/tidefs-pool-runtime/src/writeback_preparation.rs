// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::{Condvar, Mutex};

/// Bounded, unpublished flush preparation for every carrier of this import.
/// A permit keeps an immutable captured image in budget through its use.
/// It neither orders logical commits nor authorizes durable replies.
#[derive(Debug)]
pub struct WritebackPreparation {
    limit: usize,
    state: Mutex<PreparationState>,
    ready: Condvar,
}

#[derive(Debug, Default)]
struct PreparationState {
    serving: u64,
    next: u64,
    held: usize,
}

impl WritebackPreparation {
    pub(super) fn new(limit: usize) -> Self {
        Self { limit, state: Mutex::default(), ready: Condvar::new() }
    }

    /// Try the immediate path without taking a ticket away from a waiter.
    pub fn try_acquire(&self) -> Option<PreparationPermit<'_>> {
        let mut state = self.state.lock().unwrap();
        if state.serving != state.next || state.held == self.limit {
            return None;
        }
        state.next = state.next.wrapping_add(1);
        Some(self.admit(&mut state))
    }

    /// Join the queue and wait for credit. Never called under the Pool owner.
    pub fn acquire(&self) -> PreparationPermit<'_> {
        let mut state = self.state.lock().unwrap();
        let ticket = state.next;
        state.next = ticket.wrapping_add(1);
        self.acquire_queued(state, ticket)
    }

    fn acquire_queued(
        &self,
        state: std::sync::MutexGuard<'_, PreparationState>,
        ticket: u64,
    ) -> PreparationPermit<'_> {
        let mut state = self.ready.wait_while(state, |state| {
            state.serving != ticket || state.held == self.limit
        }).unwrap();
        self.admit(&mut state)
    }

    fn admit(&self, state: &mut PreparationState) -> PreparationPermit<'_> {
        state.held += 1;
        state.serving = state.serving.wrapping_add(1);
        self.wake_head(state);
        PreparationPermit(self)
    }

    fn wake_head(&self, state: &PreparationState) {
        if state.held < self.limit && state.serving != state.next {
            self.ready.notify_all();
        }
    }
}

#[must_use]
pub struct PreparationPermit<'a>(&'a WritebackPreparation);

impl Drop for PreparationPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.held -= 1;
        self.0.wake_head(&state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparation_credit_survives_a_slow_waiter_and_ticket_wrap() {
        let mut lane = WritebackPreparation::new(2);
        let state = lane.state.get_mut().unwrap();
        state.serving = u64::MAX - 1;
        state.next = u64::MAX - 1;
        let file = lane.try_acquire().unwrap();
        let volume = lane.acquire();
        assert_eq!(lane.state.lock().unwrap().serving, 0);
        assert!(lane.try_acquire().is_none());

        // The older waiter enters the queue but misses the notification.
        lane.state.lock().unwrap().next = 1;
        drop(volume);
        assert!(lane.try_acquire().is_none());
        let older = lane.acquire_queued(lane.state.lock().unwrap(), 0);
        assert!(lane.try_acquire().is_none());
        drop(file);
        let later = lane.try_acquire().unwrap();
        assert_eq!(lane.state.lock().unwrap().held, 2);
        drop((older, later));
        assert_eq!(lane.state.lock().unwrap().held, 0);
    }
}
